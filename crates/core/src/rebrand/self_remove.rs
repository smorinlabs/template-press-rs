//! Removal of `press` from a new project.

use super::identity::ValidationError;

const START: &str = "press:template-only start";
const END: &str = "press:template-only end";

/// A text with its template-only blocks cut out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutText {
    /// The remaining text, byte for byte.
    pub text: String,
    /// The number of blocks cut.
    pub blocks: usize,
}

#[derive(Clone, Copy)]
enum Marker {
    Start,
    End,
}

/// The marker on a line, if it is alone in a `#`, `//`, or `<!-- -->` comment.
fn marker(line: &str) -> Option<Marker> {
    let line = line.trim();
    let comment = line
        .strip_prefix('#')
        .or_else(|| line.strip_prefix("//"))
        .or_else(|| line.strip_prefix("<!--")?.strip_suffix("-->"))?;
    match comment.trim() {
        START => Some(Marker::Start),
        END => Some(Marker::End),
        _ => None,
    }
}

/// Cut each template-only block, with its two marker lines, out of `text`.
///
/// # Errors
///
/// Returns [`ValidationError`] for a nested, unclosed, or unopened marker. The message names the
/// marker's line, counted from 1.
pub fn cut_blocks(text: &str) -> Result<CutText, ValidationError> {
    let mut kept = String::with_capacity(text.len());
    let mut blocks = 0;
    let mut open = None;
    for (number, line) in (1_usize..).zip(text.split_inclusive('\n')) {
        match (marker(line), open) {
            (Some(Marker::Start), None) => open = Some(number),
            (Some(Marker::Start), Some(start)) => {
                return Err(ValidationError::new(format!(
                    "line {number}: `{START}` inside the block opened at line {start}"
                )));
            }
            (Some(Marker::End), Some(_)) => {
                open = None;
                blocks += 1;
            }
            (Some(Marker::End), None) => {
                return Err(ValidationError::new(format!(
                    "line {number}: `{END}` has no `{START}`"
                )));
            }
            (None, None) => kept.push_str(line),
            (None, Some(_)) => {}
        }
    }
    if let Some(start) = open {
        return Err(ValidationError::new(format!(
            "line {start}: `{START}` has no `{END}`"
        )));
    }
    Ok(CutText { text: kept, blocks })
}

#[cfg(test)]
mod tests {
    use super::cut_blocks;

    #[test]
    fn cut_blocks_removes_markers_and_content() {
        let text = "a\n  # press:template-only start\n  x\n  # press:template-only end\nb\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("a\nb\n", 1));
    }

    #[test]
    fn cut_blocks_keeps_remaining_bytes() {
        let crlf = "a\r\n// press:template-only start\r\nx\r\n// press:template-only end\r\nb";
        assert_eq!(cut_blocks(crlf).expect("crlf").text, "a\r\nb");
        let prose = "Write `press:template-only start` above it. # press:template-only end\n";
        let cut = cut_blocks(prose).expect("prose");
        assert_eq!((cut.text.as_str(), cut.blocks), (prose, 0));
    }

    #[test]
    fn cut_blocks_removes_html_comment_blocks() {
        let text =
            "a\n<!-- press:template-only start -->\nx\n<!-- press:template-only end -->\nb\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("a\nb\n", 1));
    }

    #[test]
    fn cut_blocks_removes_every_block() {
        let text = "# press:template-only start\nx\n# press:template-only end\nkeep\n\
                    // press:template-only start\ny\n// press:template-only end\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("keep\n", 2));
    }

    #[test]
    fn cut_blocks_can_empty_a_file() {
        let text = "# press:template-only start\nx\n# press:template-only end";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("", 1));
    }

    #[test]
    fn cut_blocks_ignores_text_that_is_not_exactly_a_marker() {
        let text = "press:template-only start\n\
                    ## press:template-only start\n\
                    # press:template-only start here\n\
                    # Press:template-only start\n\
                    <!-- press:template-only start\n\
                    x = 1 # press:template-only start\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), (text, 0));
    }

    #[test]
    fn cut_blocks_names_the_line_of_a_bad_marker() {
        for (text, expected) in [
            (
                "a\n# press:template-only start\nx\n# press:template-only start\n",
                "line 4: `press:template-only start` inside the block opened at line 2",
            ),
            (
                "a\n# press:template-only start\nx\n",
                "line 2: `press:template-only start` has no `press:template-only end`",
            ),
            (
                "a\nb\n# press:template-only end\n",
                "line 3: `press:template-only end` has no `press:template-only start`",
            ),
        ] {
            let error = cut_blocks(text).expect_err(expected);
            assert_eq!(error.0, expected);
        }
    }
}
