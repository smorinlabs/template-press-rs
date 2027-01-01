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

const fn label_style(ansi: AnsiColor) -> Style {
    Style::new().bold().fg_color(Some(Color::Ansi(ansi)))
}

/// Colors the `error:`, `warning:`, and `hint:` labels that start a line.
///
/// Commands write plain text, often in pieces, so each line is held until it is complete.
pub(crate) struct LabelColor<'a> {
    inner: &'a mut dyn Write,
    line: Vec<u8>,
}

impl<'a> LabelColor<'a> {
    pub(crate) const fn new(inner: &'a mut dyn Write) -> Self {
        Self {
            inner,
            line: Vec::new(),
        }
    }

    /// Write out a last line that has no newline.
    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.write_line()
    }

    fn write_line(&mut self) -> io::Result<()> {
        let line = std::mem::take(&mut self.line);
        for (label, ansi) in [
            ("error:", AnsiColor::Red),
            ("warning:", AnsiColor::Yellow),
            ("hint:", AnsiColor::Yellow),
        ] {
            if let Some(rest) = line.strip_prefix(label.as_bytes()) {
                let style = label_style(ansi);
                write!(self.inner, "{style}{label}{style:#}")?;
                return self.inner.write_all(rest);
            }
        }
        self.inner.write_all(&line)
    }
}

impl Write for LabelColor<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        for piece in buf.split_inclusive(|&b| b == b'\n') {
            self.line.extend_from_slice(piece);
            if piece.ends_with(b"\n") {
                self.write_line()?;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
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
            label_style(ansi)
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
