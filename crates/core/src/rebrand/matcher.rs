//! Identifier-aware matcher for the paranoid `verify` scanner.
//!
//! Ported from `template_press.rebrand.matcher` with guaranteed linear-time execution
//! (replacing Python's lookaround/inline-flag regex with `regex` + explicit UTF-8/ASCII
//! boundary and lower->UPPER camelCase transition checks).

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use regex::{Regex, RegexBuilder};

const REGEX_CACHE_LIMIT: usize = 512;

type MatcherRegexCache = HashMap<(String, bool), Option<Regex>>;

static REGEX_CACHE: LazyLock<RwLock<MatcherRegexCache>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Matching posture for [`find_occurrences`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    /// Identifier-aware boundary matching (including lower->UPPER camelCase right boundaries).
    Boundary,
    /// Case-insensitive literal substring matching with no boundary guards.
    Substring,
}

/// Classification of a boundary-matched occurrence span (spec E9(b)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OccurrenceKind {
    /// Standalone token (not immediately continued by `-` or `_` followed by ASCII alnum).
    Whole,
    /// Prefix of a longer separator-joined token (carrying the full extended token).
    Prefix(String),
}

/// Normalize `value` into the canonical separator-agnostic core regex pattern string.
///
/// Used both by [`find_occurrences`] in [`MatchMode::Boundary`] and as the deduplication key
/// for paranoid verifier hunts.
#[must_use]
pub fn identity_pattern_key(value: &str) -> String {
    let parts: Vec<String> = value
        .split(['_', '-', '.', ' '])
        .filter(|part| !part.is_empty())
        .map(regex::escape)
        .collect();
    parts.join("[-_. ]*")
}

fn find_boundary_match_from(
    re: &regex::Regex,
    text: &str,
    from_byte: usize,
) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut pos = from_byte;
    while pos <= text.len() {
        let m = re.find_at(text, pos)?;
        let start = m.start();
        let end = m.end();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len()
            || !bytes[end].is_ascii_alphanumeric()
            || (end > start
                && bytes[end - 1].is_ascii_lowercase()
                && bytes[end].is_ascii_uppercase());
        if left_ok && right_ok {
            return Some((start, end));
        }
        pos = next_char_boundary(text, start);
    }
    None
}

pub(crate) fn build_matcher_regex(value: &str, mode: MatchMode) -> Option<Regex> {
    if value.is_empty() {
        return None;
    }
    let is_substring = mode == MatchMode::Substring;
    if let Ok(cache) = REGEX_CACHE.read()
        && let Some(cached) = cache.get(&(value.to_owned(), is_substring))
    {
        return cached.clone();
    }
    let pattern = match mode {
        MatchMode::Substring => regex::escape(value),
        MatchMode::Boundary => {
            let core = identity_pattern_key(value);
            if core.is_empty() {
                return None;
            }
            core
        }
    };
    let compiled = RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()
        .ok();
    if let Ok(mut cache) = REGEX_CACHE.write() {
        if cache.len() >= REGEX_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert((value.to_owned(), is_substring), compiled.clone());
    }
    compiled
}

/// Find the first occurrence using a pre-compiled matcher regex.
#[must_use]
pub(crate) fn find_occurrence_from_compiled(
    text: &str,
    mode: MatchMode,
    re: &Regex,
    from_byte: usize,
) -> Option<(usize, usize)> {
    if from_byte > text.len() {
        return None;
    }
    match mode {
        MatchMode::Substring => re.find_at(text, from_byte).map(|m| (m.start(), m.end())),
        MatchMode::Boundary => find_boundary_match_from(re, text, from_byte),
    }
}

/// Find the first occurrence of `value` in `text` at or after byte offset `from_byte`.
#[must_use]
pub(crate) fn find_occurrence_from(
    text: &str,
    _field: &str,
    value: &str,
    mode: MatchMode,
    from_byte: usize,
) -> Option<(usize, usize)> {
    if from_byte > text.len() {
        return None;
    }
    let re = build_matcher_regex(value, mode)?;
    find_occurrence_from_compiled(text, mode, &re, from_byte)
}

/// Return non-overlapping `(start, end)` UTF-8 byte spans using a pre-compiled matcher regex.
#[must_use]
pub(crate) fn find_occurrences_compiled(
    text: &str,
    mode: MatchMode,
    re: &Regex,
) -> Vec<(usize, usize)> {
    match mode {
        MatchMode::Substring => re.find_iter(text).map(|m| (m.start(), m.end())).collect(),
        MatchMode::Boundary => {
            let mut spans = Vec::new();
            let mut pos = 0;
            while let Some((start, end)) = find_boundary_match_from(re, text, pos) {
                spans.push((start, end));
                pos = end.max(next_char_boundary(text, start));
            }
            spans
        }
    }
}

/// Return non-overlapping `(start, end)` UTF-8 byte spans where `value` occurs in `text`.
///
/// `_field` is accepted for API symmetry and provenance with `template-press`.
#[must_use]
pub fn find_occurrences(
    text: &str,
    _field: &str,
    value: &str,
    mode: MatchMode,
) -> Vec<(usize, usize)> {
    let Some(re) = build_matcher_regex(value, mode) else {
        return Vec::new();
    };
    find_occurrences_compiled(text, mode, &re)
}

fn next_char_boundary(text: &str, byte_idx: usize) -> usize {
    if byte_idx >= text.len() {
        return text.len() + 1;
    }
    text[byte_idx..]
        .chars()
        .next()
        .map_or(text.len() + 1, |ch| byte_idx + ch.len_utf8())
}

/// Classify a boundary-matched span as [`OccurrenceKind::Whole`] or [`OccurrenceKind::Prefix`].
#[must_use]
pub fn classify_occurrence(text: &str, span: (usize, usize)) -> OccurrenceKind {
    let (start, end) = span;
    let tail = text.as_bytes().get(end..).unwrap_or_default();
    if tail.len() < 2 || !matches!(tail[0], b'-' | b'_') || !tail[1].is_ascii_alphanumeric() {
        return OccurrenceKind::Whole;
    }
    let mut token_end = end;
    for ch in text[end..].chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            token_end += ch.len_utf8();
        } else {
            break;
        }
    }
    OccurrenceKind::Prefix(text[start..token_end].to_owned())
}

#[cfg(test)]
mod tests {
    use super::{MatchMode, OccurrenceKind, classify_occurrence, find_occurrences};

    const UNRELATED_WORDS: &[&str] = &[
        "banana",
        "keyboard",
        "umbrella",
        "wardrobe",
        "sunlight",
        "gravity",
        "mountain",
        "octopus",
        "calendar",
        "telephone",
        "compress",
        "compressed",
        "compressor",
        "express",
        "expression",
        "impression",
        "impressive",
        "pressure",
        "pressurize",
        "depression",
        "repress",
        "suppress",
        "espresso",
        "widget_demo",
        "widgetDemo",
        "gizmo_gadget",
        "acme_toolkit",
        "sample_module",
        "config_loader",
    ];

    #[test]
    fn word_traps_not_matched() {
        for word in ["compress", "express", "pressure", "Pressure", "PRESSURE"] {
            assert!(
                find_occurrences(word, "app_name", "press", MatchMode::Boundary).is_empty(),
                "word trap {word:?} must not match"
            );
        }
    }

    #[test]
    fn variants_and_repeated_separators_matched() {
        for s in [
            "0001-x-press.md",
            "PRESS_LOG",
            "demo-widget_x",
            "demoWidgetConfig",
        ] {
            let (field, val) = if s.to_lowercase().contains("widget") {
                ("package_name", "demo_widget")
            } else {
                ("app_name", "press")
            };
            assert!(
                !find_occurrences(s, field, val, MatchMode::Boundary).is_empty(),
                "expected variant match in {s:?}"
            );
        }

        for s in [
            "demo__widget",
            "demo--widget",
            "demo..widget",
            "demo  widget",
        ] {
            assert!(
                !find_occurrences(s, "package_name", "demo_widget", MatchMode::Boundary).is_empty(),
                "repeated separator {s:?} must match"
            );
        }
    }

    #[test]
    fn glued_matches_only_in_substring_mode() {
        assert!(
            find_occurrences(
                "xdemo_widgety",
                "package_name",
                "demo_widget",
                MatchMode::Boundary
            )
            .is_empty(),
            "glued occurrence must not match in boundary mode"
        );
        assert!(
            !find_occurrences(
                "xdemo_widgety",
                "package_name",
                "demo_widget",
                MatchMode::Substring
            )
            .is_empty(),
            "glued occurrence must match in substring mode"
        );
    }

    #[test]
    fn classify_occurrence_distinguishes_prefix_and_whole() {
        let text = "see demo-widget-2 docs";
        let span = find_occurrences(text, "repo_name", "demo-widget", MatchMode::Boundary)[0];
        assert_eq!(
            classify_occurrence(text, span),
            OccurrenceKind::Prefix("demo-widget-2".to_owned())
        );

        for sample in ["demo-widget", "demo-widget end", "demo-widget."] {
            let sp = find_occurrences(sample, "repo_name", "demo-widget", MatchMode::Boundary)[0];
            assert_eq!(classify_occurrence(sample, sp), OccurrenceKind::Whole);
        }

        assert_eq!(
            classify_occurrence("demo-widget-", (0, 11)),
            OccurrenceKind::Whole
        );

        for (field, val, sample) in [
            ("repo_name", "demo-widget", "clone demo-widget.git here"),
            ("app_name", "template-press", "icons/template-press.svg"),
            ("repo_name", "demo-widget", "demo-widget/releases"),
        ] {
            let sp = find_occurrences(sample, field, val, MatchMode::Boundary)[0];
            assert_eq!(
                classify_occurrence(sample, sp),
                OccurrenceKind::Whole,
                "dot or slash must classify whole in {sample:?}"
            );
        }
    }

    #[test]
    fn wordlist_has_no_false_positives() {
        for word in UNRELATED_WORDS {
            assert!(
                find_occurrences(word, "app_name", "press", MatchMode::Boundary).is_empty(),
                "false positive on {word:?} for press"
            );
            assert!(
                find_occurrences(word, "package_name", "demo_widget", MatchMode::Boundary)
                    .is_empty(),
                "false positive on {word:?} for demo_widget"
            );
        }
    }

    #[test]
    fn substring_mode_unicode_spans_and_empty_guard() {
        let text = "the PRESS release for press";
        let spans = find_occurrences(text, "app_name", "press", MatchMode::Substring);
        assert_eq!(spans.len(), 2);
        assert_eq!(&text[spans[0].0..spans[0].1], "PRESS");
        assert_eq!(&text[spans[1].0..spans[1].1], "press");

        // `İ` (U+0130) lowercases to two codepoints; byte spans must slice original text accurately.
        let unicode_text = "\u{0130} press";
        let uni_spans = find_occurrences(unicode_text, "app_name", "press", MatchMode::Substring);
        assert_eq!(uni_spans.len(), 1);
        assert_eq!(&unicode_text[uni_spans[0].0..uni_spans[0].1], "press");

        assert!(
            find_occurrences("anything at all", "app_name", "", MatchMode::Substring).is_empty(),
            "empty needle must return empty"
        );
        assert!(
            find_occurrences("anything at all", "app_name", "---", MatchMode::Boundary).is_empty(),
            "separator-only needle must return empty"
        );
    }
}
