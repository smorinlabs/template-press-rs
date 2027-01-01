//! Declared names independent of the template identity (`[rules] keep_names`).
//!
//! Ported from `template_press.rebrand.keep_names`. Deliberately neutral (design 0008):
//! depends only on `std`, `regex`, `identity`, `matcher`, and `pathing` helpers — never on
//! `substitutions`, `engine`, or `doctor`.

use std::collections::{BTreeMap, BTreeSet};

use super::identity::{
    CARGO_BIN_EXE_PREFIX, Identity, ValidationError, cargo_field_values, cargo_ident,
    display_forms, find_token_span_from, is_cargo_field,
};
use super::matcher::{
    MatchMode, OccurrenceKind, build_matcher_regex, classify_occurrence, find_occurrence_from,
    find_occurrences,
};
use super::pathing::is_python_printable;

/// Half-open UTF-8 byte span `(start, end)`.
pub type Span = (usize, usize);

const REPORT_LIMIT: usize = 20;

/// Whether the destination identity in [`validate_keep_names`] is a real user choice or
/// synthesized by `press verify` (which skips destination equality checks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DestOrigin {
    /// Real user-provided destination identity (`press rebrand`).
    Real,
    /// Synthesized verification destination (`press verify`).
    Synthetic,
}

/// One token holding a declared source name inside a longer undeclared name.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UndeclaredName {
    /// POSIX relative path where the token was observed.
    pub path: String,
    /// Surface kind: `"content"`, `"path"`, or `"symlink"`.
    #[serde(rename = "where")]
    pub where_found: String,
    /// Source identity field name (`"npm_name"`, `"cli_name"`, or a `cargo_*` tag).
    pub field: String,
    /// Source spelling of a core field embedded in a longer identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Observed undeclared token string.
    pub token: String,
}

/// Preflight result over one target's rewrite surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepCheck {
    /// Undeclared tokens extending a declared source `npm_name`, `cli_name`, or Cargo name.
    pub undeclared: Vec<UndeclaredName>,
    /// Declared `keep_names` entries that occurred nowhere on the rewrite surface.
    pub stale: Vec<String>,
}

/// Linear-time matcher for a compiled identity row used by [`RewrittenForms`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowTokenMatcher {
    /// Conservative boundary-matched identity field (`identity::find_token_span_from`).
    Conservative {
        /// Identity field name.
        field: String,
        /// Literal source value.
        value: String,
    },
    /// Plain substring match (substring-mode identity field).
    Substring {
        /// Literal source value.
        value: String,
    },
}

impl RowTokenMatcher {
    /// Whether this matcher matches exactly `span` inside `text`.
    #[must_use]
    pub fn matches_exact_span(&self, text: &str, span: Span) -> bool {
        let (start, end) = span;
        match self {
            Self::Conservative { field, value } => {
                find_token_span_from(text, field, value, start)
                    .ok()
                    .flatten()
                    == Some((start, end))
            }
            Self::Substring { value } => text.get(start..end) == Some(value.as_str()),
        }
    }
}

/// What the compiled rewrite rows actually rewrite on one `(path, where, text)` surface subject.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewrittenForms {
    /// Identity values rewritten on this subject (matched with `npm_name` boundaries).
    pub tokens: BTreeSet<String>,
    /// Rendered `[[replace]]` source literals rewritten on this subject.
    pub literals: BTreeSet<String>,
    /// Compiled identity row matchers proving a bare `-`/`_`-touching span is rewritten.
    pub matchers: Vec<RowTokenMatcher>,
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_scope_byte(b: u8) -> bool {
    is_name_byte(b) || b == b'.'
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

/// Sorted half-open UTF-8 byte spans of each exact kept name using `npm_name` boundaries.
///
/// Overlapping matches of one name are preserved; spans of different names are never merged.
#[must_use]
pub fn kept_spans(text: &str, names: &[String]) -> Vec<Span> {
    if names.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let mut spans = BTreeSet::new();
    for name in names {
        if name.is_empty() || !text.contains(name.as_str()) {
            continue;
        }
        let mut pos = 0;
        while pos <= text.len() {
            let Ok(Some((start, end))) = find_token_span_from(text, "npm_name", name, pos) else {
                break;
            };
            spans.insert((start, end));
            pos = next_char_boundary(text, start);
        }
    }
    spans.into_iter().collect()
}

/// Drop only spans wholly inside one kept span; a partial overlap remains a leak.
#[must_use]
pub fn outside_kept(spans: &[Span], kept: &[Span]) -> Vec<Span> {
    spans
        .iter()
        .copied()
        .filter(|&(start, end)| !kept.iter().any(|&(low, high)| low <= start && end <= high))
        .collect()
}

/// True when the half-open `span` shares zero characters with any kept span.
#[must_use]
pub fn disjoint_from_kept(span: Span, kept: &[Span]) -> bool {
    let (start, end) = span;
    kept.iter().all(|&(low, high)| end <= low || start >= high)
}

/// Kept spans of `parts[index]` in that component's own byte coordinates.
#[must_use]
pub fn component_kept_spans(parts: &[&str], index: usize, names: &[String]) -> Vec<Span> {
    let offset: usize = parts[..index].iter().map(|p| p.len() + 1).sum();
    let length = parts[index].len();
    let joined = parts.join("/");
    let mut clipped = BTreeSet::new();
    for (start, end) in kept_spans(&joined, names) {
        if start < offset + length && end > offset {
            clipped.insert((start.saturating_sub(offset), (end - offset).min(length)));
        }
    }
    clipped.into_iter().collect()
}

/// Find matches produced by `find_from(text, pos)` that are not wholly inside a kept span.
///
/// A dropped match advances by one Unicode scalar value so it never shadows an overlapping leak.
#[must_use]
pub fn matches_outside_kept<F>(text: &str, kept: &[Span], mut find_from: F) -> Vec<Span>
where
    F: FnMut(&str, usize) -> Option<Span>,
{
    let mut spans = Vec::new();
    let mut pos = 0;
    while pos <= text.len() {
        let Some((start, end)) = find_from(text, pos) else {
            break;
        };
        if !kept.iter().any(|&(low, high)| low <= start && end <= high) {
            spans.push((start, end));
            let step = next_char_boundary(text, start);
            pos = end.max(step);
        } else {
            pos = next_char_boundary(text, start);
        }
    }
    spans
}

/// Paranoid `matcher::find_occurrences` minus matches wholly inside any kept span.
#[must_use]
pub fn find_outside_kept(
    text: &str,
    field: &str,
    value: &str,
    mode: MatchMode,
    kept: &[Span],
) -> Vec<Span> {
    if kept.is_empty() {
        return find_occurrences(text, field, value, mode);
    }
    matches_outside_kept(text, kept, |t, pos| {
        find_occurrence_from(t, field, value, mode, pos)
    })
}

/// Pre-compiled variant of [`find_outside_kept`] avoiding per-call regex cache lookups.
#[cfg(feature = "config")]
#[must_use]
pub(crate) fn find_outside_kept_compiled(
    text: &str,
    mode: MatchMode,
    re: &regex::Regex,
    kept: &[Span],
) -> Vec<Span> {
    if kept.is_empty() {
        return super::matcher::find_occurrences_compiled(text, mode, re);
    }
    matches_outside_kept(text, kept, |t, pos| {
        super::matcher::find_occurrence_from_compiled(t, mode, re, pos)
    })
}

/// Whether exact literal `needle` occurs in `text` outside every kept span.
#[must_use]
pub fn literal_occurs(text: &str, needle: &str, kept: &[Span]) -> bool {
    if needle.is_empty() {
        return false;
    }
    if kept.is_empty() {
        return text.contains(needle);
    }
    !matches_outside_kept(text, kept, |t, pos| {
        t.get(pos..)
            .and_then(|s| s.find(needle))
            .map(|rel| (pos + rel, pos + rel + needle.len()))
    })
    .is_empty()
}

/// Find rewritable matches sharing no characters with any kept span.
///
/// A suppressed match advances by one Unicode scalar value so it cannot shadow a disjoint match.
#[must_use]
pub fn disjoint_matches<F>(text: &str, kept: &[Span], mut find_from: F) -> Vec<Span>
where
    F: FnMut(&str, usize) -> Option<Span>,
{
    let mut spans = Vec::new();
    let mut pos = 0;
    while pos <= text.len() {
        let Some((start, end)) = find_from(text, pos) else {
            break;
        };
        if disjoint_from_kept((start, end), kept) {
            spans.push((start, end));
            pos = if end > start {
                end
            } else {
                next_char_boundary(text, start)
            };
        } else {
            pos = next_char_boundary(text, start);
        }
    }
    spans
}

/// Whether renaming `before` -> `after` drops any occurrence of any declared kept name.
#[must_use]
pub fn loses_kept_name(before: &str, after: &str, names: &[String]) -> bool {
    names.iter().any(|name| {
        let single = std::slice::from_ref(name);
        kept_spans(after, single).len() < kept_spans(before, single).len()
    })
}

/// Replace sorted disjoint `spans` in `text` with literal `replacement`, returning shifted kept spans.
#[must_use]
pub fn splice_outside_kept(
    text: &str,
    spans: &[Span],
    replacement: &str,
    kept: &[Span],
) -> (String, Vec<Span>) {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for &(start, end) in spans {
        out.push_str(&text[copied..start]);
        out.push_str(replacement);
        copied = end;
    }
    out.push_str(&text[copied..]);

    let shifted = kept
        .iter()
        .map(|&(low, high)| {
            let mut delta: isize = 0;
            for &(start, end) in spans {
                if end <= low {
                    delta += replacement.len().cast_signed() - (end - start).cast_signed();
                }
            }
            (
                (low.cast_signed() + delta).cast_unsigned(),
                (high.cast_signed() + delta).cast_unsigned(),
            )
        })
        .collect();
    (out, shifted)
}

fn identity_forms(identity: &Identity) -> BTreeSet<String> {
    let mut forms: BTreeSet<String> = identity
        .as_ordered_fields()
        .into_iter()
        .map(|(_, v)| v)
        .collect();
    forms.insert(identity.package_name.replace('_', "-"));
    if let Some(ref dn) = identity.display_name {
        let df = display_forms(dn);
        forms.insert(df.spaced);
        forms.insert(df.pascal);
        forms.insert(df.camel);
    }
    for val in cargo_field_values(identity).into_values() {
        forms.insert(val);
    }
    forms
}

fn normalized_spelling(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_' | '.' | ' '))
        .collect()
}

fn identity_core(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && !is_name_byte(bytes[start]) {
        start += 1;
    }
    while end > start && !is_name_byte(bytes[end - 1]) {
        end -= 1;
    }
    let core = &name[start..end];
    if core.contains('/') && name[..start].contains('@') {
        format!("@{core}")
    } else {
        core.to_owned()
    }
}

fn is_identity_spelling(name: &str, forms: &BTreeSet<String>) -> bool {
    if forms.contains(name) {
        return true;
    }
    let core = identity_core(name);
    if core.is_empty() {
        return false;
    }
    if forms.contains(&core) {
        return true;
    }
    if core.starts_with(['-', '_']) || core.ends_with(['-', '_']) {
        return false;
    }
    let norm = normalized_spelling(&core);
    forms.iter().any(|f| normalized_spelling(f) == norm)
}

fn find_complete_name_matches(text: &str, value: &str) -> Vec<Span> {
    if value.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let scoped_val = value.starts_with('@');
    let mut out = Vec::new();
    let mut pos = 0;
    while pos <= text.len() {
        let Some(rel) = text[pos..].find(value) else {
            break;
        };
        let start = pos + rel;
        let end = start + value.len();
        let left_ok = if start == 0 {
            true
        } else if scoped_val {
            !matches!(bytes[start - 1], b'_' | b'-')
        } else {
            !is_name_byte(bytes[start - 1])
        };
        let right_ok = if end == bytes.len() {
            true
        } else if is_name_byte(bytes[end]) {
            false
        } else if matches!(bytes[end], b'.' | b'~') {
            !bytes.get(end + 1).is_some_and(|&b| is_name_byte(b))
        } else {
            true
        };
        if left_ok && right_ok {
            out.push((start, end));
            pos = end;
        } else {
            pos = next_char_boundary(text, start);
        }
    }
    out
}

fn scoped_start(text: &str, start: usize, end: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if start == 0 || bytes[start - 1] != b'/' {
        return None;
    }
    if bytes.get(end).is_some_and(|&b| is_name_byte(b)) {
        return None;
    }
    let mut at = start - 1;
    while at > 0 && is_scope_byte(bytes[at - 1]) {
        at -= 1;
    }
    if at == start - 1 || at == 0 || bytes[at - 1] != b'@' {
        return None;
    }
    at -= 1;
    if at > 0 && bytes[at - 1].is_ascii_alphanumeric() {
        return None;
    }
    while at > 0 && is_name_byte(bytes[at - 1]) {
        at -= 1;
    }
    Some(at)
}

fn contained_source_name(name: &str, source: &Identity) -> Option<(String, String)> {
    let core = identity_core(name);
    let cargo_vals = cargo_field_values(source);
    if core.starts_with(CARGO_BIN_EXE_PREFIX) {
        for (field, val) in &cargo_vals {
            if core == format!("{CARGO_BIN_EXE_PREFIX}{val}") {
                return Some((field.clone(), val.clone()));
            }
        }
    }
    let mut candidates: Vec<(String, String)> = Vec::new();
    if let Some(ref v) = source.npm_name {
        candidates.push(("npm_name".to_owned(), v.clone()));
    }
    if let Some(ref v) = source.cli_name {
        candidates.push(("cli_name".to_owned(), v.clone()));
    }
    for (field, val) in cargo_vals {
        candidates.push((field, val));
    }
    for (field, val) in candidates {
        for (start, end) in find_complete_name_matches(name, &val) {
            if val.contains('/') || scoped_start(name, start, end).is_none() {
                return Some((field, val));
            }
        }
    }
    None
}

/// Refuse any `keep_names` entry that is malformed, equals a source/destination identity value,
/// or contains a complete source `npm_name`, `cli_name`, or Cargo name.
pub fn validate_keep_names(
    names: &[String],
    source: &Identity,
    dest: &Identity,
    dest_origin: DestOrigin,
) -> Result<(), ValidationError> {
    let source_forms = identity_forms(source);
    let dest_forms = match dest_origin {
        DestOrigin::Real => identity_forms(dest),
        DestOrigin::Synthetic => BTreeSet::new(),
    };
    for name in names {
        if name.trim().is_empty() {
            return Err(ValidationError::new(format!(
                "keep_names entry must not be empty: {name:?}"
            )));
        }
        if name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        {
            return Err(ValidationError::new(format!(
                "keep_names entry must not contain control characters: {name:?}"
            )));
        }
        if is_identity_spelling(name, &source_forms) {
            return Err(ValidationError::new(format!(
                "keep_names entry {name:?} equals a source identity value; \
                 an identity value cannot be kept"
            )));
        }
        if is_identity_spelling(name, &dest_forms) {
            return Err(ValidationError::new(format!(
                "keep_names entry {name:?} equals a destination identity value; \
                 an identity value cannot be kept"
            )));
        }
        if let Some((field, val)) = contained_source_name(name, source) {
            return Err(ValidationError::new(format!(
                "keep_names entry {name:?} contains the source {field} {val:?} \
                 as a complete name, so it cannot be kept; rename it"
            )));
        }
    }
    Ok(())
}

fn json_quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn keep_line(token: &str) -> String {
    format!("keep_names = [{}]", json_quote_str(token))
}

/// Suggest a `keep_names = ["<token>"]` line for a match that prefixes a longer name.
#[must_use]
pub fn sibling_guidance(text: &str, span: Span, source: Option<&Identity>) -> Option<String> {
    if !matches!(classify_occurrence(text, span), OccurrenceKind::Prefix(_)) {
        return None;
    }
    let bytes = text.as_bytes();
    let (start, mut end) = span;
    while end < bytes.len() && is_name_byte(bytes[end]) {
        end += 1;
    }
    let token = &text[start..end];
    if let Some(src) = source {
        let forms = identity_forms(src);
        if is_identity_spelling(token, &forms) || contained_source_name(token, src).is_some() {
            return None;
        }
    }
    Some(keep_line(token))
}

fn literal_spans(text: &str, literals: &BTreeSet<String>) -> Vec<Span> {
    let mut spans = Vec::new();
    for lit in literals {
        if lit.is_empty() {
            continue;
        }
        let mut pos = 0;
        while pos <= text.len() {
            let Some(rel) = text[pos..].find(lit.as_str()) else {
                break;
            };
            let start = pos + rel;
            spans.push((start, start + lit.len()));
            pos = next_char_boundary(text, start);
        }
    }
    spans
}

fn is_joined(part: &str, sep: Option<u8>) -> bool {
    matches!(sep, Some(b'-' | b'_')) && part.bytes().any(|b| !matches!(b, b'-' | b'_'))
}

fn row_rewrites(matchers: &[RowTokenMatcher], text: &str, span: Span) -> bool {
    matchers.iter().any(|m| m.matches_exact_span(text, span))
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal per-text helper threading precomputed spans"
)]
fn sibling_tokens(
    text: &str,
    value: &str,
    re: &regex::Regex,
    forms: &BTreeSet<String>,
    rewritten: &RewrittenForms,
    kept: &[Span],
    covered: &[Span],
    exempt_other_case: bool,
) -> Vec<String> {
    let bytes = text.as_bytes();
    let multi_part = value.contains(['-', '_', '/']);
    let mut occupied: Option<Vec<Span>> = None;
    let mut tokens = Vec::new();
    let mut pos = 0;

    while pos <= text.len() {
        let Some(m) = re.find_at(text, pos) else {
            break;
        };
        let m_start = m.start();
        let m_end = m.end();
        pos = next_char_boundary(text, m_start);
        if outside_kept(&[(m_start, m_end)], covered).is_empty() {
            continue;
        }

        let mut start = m_start;
        let mut end = m_end;
        let scoped = if value.contains('/') {
            None
        } else {
            scoped_start(text, start, end)
        };
        if let Some(sc_start) = scoped {
            start = sc_start;
        } else {
            while start > 0 && is_name_byte(bytes[start - 1]) {
                start -= 1;
            }
            while end < bytes.len() && is_name_byte(bytes[end]) {
                end += 1;
            }
            if (start, end) == (m_start, m_end) {
                continue;
            }
            let left = &text[start..m_start];
            let right = &text[m_end..end];
            let camel_tail = m_end > m_start
                && m_end < bytes.len()
                && bytes[m_end - 1].is_ascii_lowercase()
                && bytes[m_end].is_ascii_uppercase();
            let left_alnum = m_start > 0 && bytes[m_start - 1].is_ascii_alphanumeric();
            let right_alnum = m_end < bytes.len() && bytes[m_end].is_ascii_alphanumeric();
            let inside_word = left_alnum || (right_alnum && !camel_tail);
            let is_join = is_joined(left, left.as_bytes().last().copied())
                || is_joined(right, right.as_bytes().first().copied())
                || camel_tail;
            let full_tok = &text[start..end];
            let is_unrewritten_identity =
                forms.contains(full_tok) && !rewritten.tokens.contains(full_tok);

            if !(multi_part || !inside_word || is_unrewritten_identity) {
                continue;
            }
            if !multi_part
                && !is_join
                && !inside_word
                && row_rewrites(&rewritten.matchers, text, (m_start, m_end))
            {
                continue;
            }
            if exempt_other_case
                && &text[m_start..m_end] != value
                && row_rewrites(&rewritten.matchers, text, (m_start, m_end))
            {
                continue;
            }
        }

        if outside_kept(&[(start, end)], kept).is_empty() {
            continue;
        }
        let occ = occupied.get_or_insert_with(|| {
            let tok_vec: Vec<String> = rewritten.tokens.iter().cloned().collect();
            let mut spans = kept_spans(text, &tok_vec);
            spans.extend(literal_spans(text, &rewritten.literals));
            spans
        });
        if outside_kept(&[(start, end)], occ).is_empty() {
            continue;
        }
        tokens.push(text[start..end].to_owned());
    }
    tokens
}

/// Find undeclared sibling names and stale `keep_names` entries across rewrite surface rows.
#[must_use]
pub fn check_keep_surfaces<'a, F>(
    surfaces: &[(String, String, String)],
    source: &Identity,
    names: &[String],
    rewritten: Option<F>,
    dependency_names: &[String],
    cargo_dependency_names: &[String],
) -> KeepCheck
where
    F: FnMut(&str, &str, &str) -> RewrittenForms + 'a,
{
    check_keep_surfaces_covered(
        surfaces,
        source,
        names,
        rewritten,
        |_, _, _, _| Vec::new(),
        dependency_names,
        cargo_dependency_names,
    )
}

/// [`check_keep_surfaces`], where `covered(path, where, text, field)` gives the spans in which a
/// rewrite row already replaces `field`'s value as intended. Names there are not undeclared.
pub(crate) fn check_keep_surfaces_covered<F>(
    surfaces: &[(String, String, String)],
    source: &Identity,
    names: &[String],
    mut rewritten: Option<F>,
    covered: impl Fn(&str, &str, &str, &str) -> Vec<Span>,
    dependency_names: &[String],
    cargo_dependency_names: &[String],
) -> KeepCheck
where
    F: FnMut(&str, &str, &str) -> RewrittenForms,
{
    let mut values: Vec<(String, String)> = Vec::new();
    if let Some(ref v) = source.npm_name {
        values.push(("npm_name".to_owned(), v.clone()));
    }
    if let Some(ref v) = source.cli_name {
        values.push(("cli_name".to_owned(), v.clone()));
    }
    for (field, val) in cargo_field_values(source) {
        values.push((field, val));
    }
    if values.is_empty() && names.is_empty() {
        return KeepCheck {
            undeclared: Vec::new(),
            stale: Vec::new(),
        };
    }

    let forms = identity_forms(source);
    let bin_env_tokens: BTreeSet<String> = cargo_field_values(source)
        .into_values()
        .map(|v| format!("{CARGO_BIN_EXE_PREFIX}{v}"))
        .collect();

    let compiled_values: Vec<(&str, &str, bool, regex::Regex)> = values
        .iter()
        .filter_map(|(field, value)| {
            build_matcher_regex(value, MatchMode::Substring)
                .map(|re| (field.as_str(), value.as_str(), is_cargo_field(field), re))
        })
        .collect();

    let mut undeclared_order: Vec<(String, String, String)> = Vec::new();
    let mut undeclared_map: BTreeMap<(String, String, String), UndeclaredName> = BTreeMap::new();
    let mut unseen: Vec<String> = names.to_vec();

    for (path, where_found, text) in surfaces {
        if !unseen.is_empty() {
            unseen.retain(|name| kept_spans(text, std::slice::from_ref(name)).is_empty());
        }
        let active_values: Vec<&(&str, &str, bool, regex::Regex)> = compiled_values
            .iter()
            .filter(|(_, _, _, re)| re.is_match(text))
            .collect();
        if active_values.is_empty() {
            continue;
        }
        let kept = kept_spans(text, names);
        let subject = rewritten
            .as_mut()
            .map_or_else(RewrittenForms::default, |f| f(path, where_found, text));
        for &&(field, value, is_cargo, ref re) in &active_values {
            let covered = covered(path, where_found, text, field);
            for token in
                sibling_tokens(text, value, re, &forms, &subject, &kept, &covered, is_cargo)
            {
                if bin_env_tokens.contains(&token) {
                    continue;
                }
                let key = (path.clone(), where_found.clone(), token.clone());
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    undeclared_map.entry(key.clone())
                {
                    undeclared_order.push(key);
                    slot.insert(UndeclaredName {
                        value: None,
                        path: path.clone(),
                        where_found: where_found.clone(),
                        field: field.to_owned(),
                        token,
                    });
                }
            }
        }
    }

    // Extended npm dependency keys (`pkg.extra` / `pkg~extra`).
    if !dependency_names.is_empty() {
        let manifest_subject = rewritten
            .as_mut()
            .map_or_else(RewrittenForms::default, |f| {
                f("package.json", "content", "")
            });
        let node_values: Vec<&(String, String)> =
            values.iter().filter(|(f, _)| !is_cargo_field(f)).collect();
        for dep in dependency_names {
            if manifest_subject.tokens.contains(dep) || manifest_subject.literals.contains(dep) {
                continue;
            }
            let kept = kept_spans(dep, names);
            for (field, value) in &node_values {
                if dep.starts_with(value.as_str())
                    && matches!(dep.as_bytes().get(value.len()), Some(b'.' | b'~'))
                    && !outside_kept(&[(0, value.len())], &kept).is_empty()
                {
                    let key = ("package.json".to_owned(), "content".to_owned(), dep.clone());
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        undeclared_map.entry(key.clone())
                    {
                        undeclared_order.push(key);
                        slot.insert(UndeclaredName {
                            value: None,
                            path: "package.json".to_owned(),
                            where_found: "content".to_owned(),
                            field: field.clone(),
                            token: dep.clone(),
                        });
                    }
                }
            }
        }
    }

    // Extended external Cargo dependency names (`acme_core_extra` / `acme-core-extra`).
    if !cargo_dependency_names.is_empty() {
        let cargo_subject = rewritten
            .as_mut()
            .map_or_else(RewrittenForms::default, |f| f("Cargo.toml", "content", ""));
        let reported_tokens: BTreeSet<String> =
            undeclared_map.values().map(|u| u.token.clone()).collect();
        let cargo_vals = cargo_field_values(source);
        for dep in cargo_dependency_names {
            if reported_tokens.contains(dep)
                || cargo_subject.tokens.contains(dep)
                || cargo_subject.literals.contains(dep)
            {
                continue;
            }
            let ident = cargo_ident(dep);
            let kept = kept_spans(dep, names);
            for (field, value) in &cargo_vals {
                let base = cargo_ident(value);
                if ident.starts_with(base.as_str())
                    && ident.as_bytes().get(base.len()) == Some(&b'_')
                    && !outside_kept(&[(0, base.len())], &kept).is_empty()
                {
                    let key = ("Cargo.toml".to_owned(), "content".to_owned(), dep.clone());
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        undeclared_map.entry(key.clone())
                    {
                        undeclared_order.push(key);
                        slot.insert(UndeclaredName {
                            value: None,
                            path: "Cargo.toml".to_owned(),
                            where_found: "content".to_owned(),
                            field: field.clone(),
                            token: dep.clone(),
                        });
                    }
                    break;
                }
            }
        }
    }

    let undeclared = undeclared_order
        .into_iter()
        .filter_map(|k| undeclared_map.remove(&k))
        .collect();
    KeepCheck {
        undeclared,
        stale: unseen,
    }
}

/// Render the exit-1 refusal message listing undeclared names and suggested `keep_names` lines.
#[must_use]
pub fn render_undeclared(findings: &[UndeclaredName], source: &Identity) -> String {
    let identity = identity_forms(source);
    let declared = if findings.iter().any(|item| is_cargo_field(&item.field)) {
        "npm_name, cli_name, or Cargo name"
    } else {
        "npm_name or cli_name"
    };
    let mut lines = if findings.iter().all(|item| item.value.is_some()) {
        vec![
            "error: source names would survive inside identifiers. Nothing written, no receipt."
                .to_owned(),
        ]
    } else {
        vec![format!(
            "error: {} undeclared name(s) contain a declared {declared}; nothing written, no receipt.",
            findings.len()
        )]
    };
    for item in findings.iter().take(REPORT_LIMIT) {
        let path = if item.path.chars().all(is_python_printable) {
            item.path.clone()
        } else {
            format!("{:?}", item.path)
        };
        if let Some(value) = &item.value {
            let token = &item.token;
            lines.push(format!(
                "error: {path}: {token} extends {} {}",
                item.field,
                json_quote_str(value)
            ));
            let suggestion = match item.field.as_str() {
                "display_name" => token
                    .contains(&display_forms(value).pascal)
                    .then_some("display_name_pascal"),
                f if token.contains(value) => Some(f),
                "app_name" if token.contains(&source.app_name_upper()) => Some("app_name_upper"),
                _ => None,
            };
            if let Some(field) = suggestion {
                lines.push(format!(
                    "  rewrite it:  substring_rewrite_fields = [\"{field}\"]"
                ));
            }
            if !is_identity_spelling(token, &identity)
                && contained_source_name(token, source).is_none()
            {
                let prefix = if suggestion.is_some() { "or " } else { "" };
                lines.push(format!("  {prefix}keep it:  {}", keep_line(token)));
            } else {
                lines.push(
                    "  this token cannot be kept. Rename it or add a [[replace]] rule.".to_owned(),
                );
            }
            continue;
        }
        lines.push(format!("  [{}] {path}: {}", item.where_found, item.token));
        if is_identity_spelling(&item.token, &identity) {
            lines.push(
                "    this spelling is a source identity value that no row \
                 rewrites here, so it cannot be kept; rename it or change \
                 that field in the press"
                    .to_owned(),
            );
        } else if let Some((field, val)) = contained_source_name(&item.token, source) {
            lines.push(format!(
                "    this token contains the source {field} {val:?}, so it cannot be kept; rename it"
            ));
        } else {
            lines.push(format!("    {}", keep_line(&item.token)));
        }
    }
    if findings.len() > REPORT_LIMIT {
        lines.push(format!("  and {} more", findings.len() - REPORT_LIMIT));
    }
    lines.push(
        "hint: if a name is independent of this template, add it to [rules] \
         keep_names in press/press-rules.toml; otherwise rename it."
            .to_owned(),
    );
    lines.join("\n")
}

/// Render one non-fatal stderr warning per `keep_names` entry found on no rewrite surface.
#[must_use]
pub fn render_stale(names: &[String]) -> Vec<String> {
    names
        .iter()
        .map(|name| {
            format!(
                "warning: keep_names entry '{name}' is stale: it occurs nowhere on the rewrite surface"
            )
        })
        .collect()
}

/// Use the verifier's broader boundaries to catch identifiers the rewrite pass
/// would leave behind. Keep spans and replacement literals are file-relative,
/// including literals spanning multiple lines.
#[cfg(feature = "config")]
pub(crate) fn embedded_names(
    surfaces: &[(String, String, String)],
    fields: &[(String, String)],
    config: &super::verify_config::VerifyConfig,
    rules: &super::rules::Rules,
    rewritten: &impl Fn(&str, &str, &str) -> RewrittenForms,
) -> Result<Vec<UndeclaredName>, ValidationError> {
    use super::verifier::Finding;
    let mut hits = Vec::new();
    let mut texts = BTreeMap::new();
    let patterns: Vec<_> = fields
        .iter()
        .filter_map(|(field, value)| {
            let mode = if config.substring_fields.contains(field) {
                MatchMode::Substring
            } else {
                MatchMode::Boundary
            };
            Some((field, value, mode, build_matcher_regex(value, mode)?))
        })
        .collect();
    for (path, place, text) in surfaces {
        if path.split('/').any(|p| rules.verify_ignore.contains(p))
            || !patterns.iter().any(|(_, _, _, re)| re.is_match(text))
        {
            continue;
        }
        let forms = rewritten(path, place, text);
        let kept = kept_spans(text, &rules.keep_names);
        let mut occupied = literal_spans(text, &forms.literals);
        for row in &forms.matchers {
            match row {
                RowTokenMatcher::Substring { value } => {
                    occupied.extend(text.match_indices(value).map(|(i, v)| (i, i + v.len())))
                }
                RowTokenMatcher::Conservative { field, value } => {
                    let mut pos = 0;
                    while let Some((start, end)) = find_token_span_from(text, field, value, pos)? {
                        occupied.push((start, end));
                        pos = end.max(pos + 1);
                    }
                }
            }
        }
        occupied.sort_unstable();
        let mut limit = 0;
        for (_, end) in &mut occupied {
            limit = limit.max(*end);
            *end = limit;
        }
        let content = place == "content";
        if content {
            texts.insert(path.as_str(), text.as_str());
        }
        for &(field, value, mode, ref re) in &patterns {
            for (start, end) in find_outside_kept_compiled(text, mode, re, &kept) {
                let idx = occupied.partition_point(|&(lo, _)| lo <= start);
                if idx > 0 && occupied[idx - 1].1 >= end {
                    continue;
                }
                let (mut left, mut right) = (start, end);
                while left > 0 && is_name_byte(text.as_bytes()[left - 1]) {
                    left -= 1;
                }
                while right < text.len() && is_name_byte(text.as_bytes()[right]) {
                    right += 1;
                }
                if (left, right) == (start, end) {
                    continue;
                }
                let token = &text[left..right];
                if place == "path" && text.starts_with("press/") && left == 0 {
                    continue;
                }
                let line =
                    content.then(|| text[..start].bytes().filter(|&b| b == b'\n').count() + 1);
                hits.push(Finding {
                    path: path.clone(),
                    field: field.clone(),
                    value: value.clone(),
                    where_kind: place.clone(),
                    line,
                    col: Some(start),
                    context: token.to_owned(),
                    note: None,
                });
            }
        }
    }
    let (visible, _) = super::ignores::apply_ignores(
        &hits,
        &config.ignores,
        |p| Ok(p.to_owned()),
        |p, n| {
            texts
                .get(p)?
                .lines()
                .nth(n.checked_sub(1)?)
                .map(str::to_owned)
        },
    )?;
    let mut seen = BTreeSet::new();
    Ok(visible
        .into_iter()
        .filter(|h| seen.insert((h.path.clone(), h.where_kind.clone(), h.context.clone())))
        .map(|h| UndeclaredName {
            path: h.path,
            where_found: h.where_kind,
            field: h.field,
            value: Some(h.value),
            token: h.context,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{
        DestOrigin, RewrittenForms, RowTokenMatcher, check_keep_surfaces, component_kept_spans,
        disjoint_from_kept, disjoint_matches, find_outside_kept, kept_spans, literal_occurs,
        loses_kept_name, outside_kept, render_stale, render_undeclared, sibling_guidance,
        splice_outside_kept, validate_keep_names,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::matcher::MatchMode;

    const KEPT: &str = "@acme/widget-extra";

    fn source_id() -> Identity {
        let mut cargo = BTreeMap::new();
        cargo.insert("core".to_owned(), "acme-core".to_owned());
        Identity {
            package_name: "acme_core".to_owned(),
            repo_name: "acme-repo".to_owned(),
            app_name: "acmeapp".to_owned(),
            author: "Acme Author".to_owned(),
            email: "author@example.test".to_owned(),
            owner: "acme".to_owned(),
            display_name: Some("Acme Widget".to_owned()),
            npm_name: Some("@acme/widget".to_owned()),
            cli_name: Some("acme-cli".to_owned()),
            cargo_names: cargo,
        }
    }

    fn dest_id() -> Identity {
        Identity {
            package_name: "other_core".to_owned(),
            repo_name: "other-repo".to_owned(),
            app_name: "otherapp".to_owned(),
            author: "Other Author".to_owned(),
            email: "other@example.test".to_owned(),
            owner: "other-owner".to_owned(),
            display_name: Some("Other Thing".to_owned()),
            npm_name: Some("@new/x".to_owned()),
            cli_name: Some("new-cli".to_owned()),
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn kept_spans_outside_disjoint_component_and_splice() {
        let k = vec!["@a/b-c".to_owned()];
        assert_eq!(kept_spans("@a/b-c/sub", &k), vec![(0, 6)]);
        assert!(kept_spans("@a/b-c-2", &k).is_empty());
        assert!(kept_spans("@A/B-C", &k).is_empty());
        assert_eq!(
            kept_spans("a.b.c", &["a.b".to_owned(), "b.c".to_owned()]),
            vec![(0, 3), (2, 5)]
        );
        assert!(outside_kept(&[(0, 4)], &[(0, 6)]).is_empty());
        assert_eq!(outside_kept(&[(4, 8)], &[(0, 6)]), vec![(4, 8)]);
        assert_eq!(outside_kept(&[(0, 5)], &[(0, 3), (2, 5)]), vec![(0, 5)]);

        assert!(disjoint_from_kept((0, 2), &[(2, 8)]));
        assert!(!disjoint_from_kept((2, 4), &[(2, 8)]));
        assert!(!disjoint_from_kept((5, 7), &[(2, 8)]));
        assert!(disjoint_from_kept((8, 9), &[(2, 8)]));

        let parts = ["packages", "@acme", "widget-extra", "index.ts"];
        let kept_list = vec![KEPT.to_owned()];
        assert_eq!(component_kept_spans(&parts, 1, &kept_list), vec![(0, 5)]);
        assert_eq!(component_kept_spans(&parts, 2, &kept_list), vec![(0, 12)]);
        assert!(component_kept_spans(&parts, 0, &kept_list).is_empty());
        assert!(component_kept_spans(&["@acme", "widget-extra-2"], 0, &kept_list).is_empty());

        // Hidden match behind a suppressed overlap is still found by disjoint_matches.
        let text = "x.a.a.a";
        let kept_xa = kept_spans(text, &["x.a".to_owned()]);
        let matches = disjoint_matches(text, &kept_xa, |t, pos| {
            t[pos..].find("a.a").map(|r| (pos + r, pos + r + 3))
        });
        assert_eq!(matches, vec![(4, 7)]);
        let (spliced, shifted) = splice_outside_kept(text, &matches, "Z", &kept_xa);
        assert_eq!(spliced, "x.a.Z");
        assert_eq!(shifted, vec![(0, 3)]);

        assert!(loses_kept_name(
            "@acme/widget-extra/a",
            "@new/x-extra/a",
            &kept_list
        ));
        assert!(!loses_kept_name(
            "@acme/widget-extra/a",
            "@acme/widget-extra/b",
            &kept_list
        ));
        assert!(literal_occurs("foo bar", "bar", &[(0, 3)]));
        assert!(!literal_occurs("foo bar", "foo", &[(0, 3)]));
        assert_eq!(
            find_outside_kept(
                "acme @acme/widget-extra",
                "owner",
                "acme",
                MatchMode::Boundary,
                &[(5, 23)]
            ),
            vec![(0, 4)]
        );
    }

    #[test]
    fn validate_keep_names_and_sibling_guidance() {
        let src = source_id();
        let dst = dest_id();
        validate_keep_names(&[KEPT.to_owned()], &src, &dst, DestOrigin::Real)
            .expect("independent sibling accepted");
        validate_keep_names(
            std::slice::from_ref(&dst.repo_name),
            &src,
            &dst,
            DestOrigin::Synthetic,
        )
        .expect("synthetic dest skipped");

        for bad in [
            "",
            "   ",
            "a\x00b",
            "a\nb",
            "a\u{2028}b",
            "@acme/widget",
            "acme-repo",
            "ACMEAPP",
            "AcmeWidget",
            "acmeWidget",
            "acme-core",
            "other-repo",
            "OtherThing",
            "other-core",
            "widget-extra@acme/widget",
            "CARGO_BIN_EXE_acme-core",
        ] {
            assert!(
                validate_keep_names(&[bad.to_owned()], &src, &dst, DestOrigin::Real).is_err(),
                "expected validate_keep_names to reject {bad:?}"
            );
        }
        // Touching `-` or `_` before `@` is a distinct token, so x-@acme/widget is allowed.
        validate_keep_names(&["x-@acme/widget".to_owned()], &src, &dst, DestOrigin::Real)
            .expect("hyphen-prefixed scoped token allowed");

        // Unscoped basename inside another scope is allowed.
        let mut unscoped_src = src.clone();
        unscoped_src.npm_name = Some("widget".to_owned());
        validate_keep_names(
            &["@other/widget".to_owned()],
            &unscoped_src,
            &dst,
            DestOrigin::Real,
        )
        .expect("other scope basename allowed");

        assert_eq!(
            sibling_guidance("use acme-extra here", (4, 8), Some(&src)).as_deref(),
            Some("keep_names = [\"acme-extra\"]")
        );
        assert_eq!(sibling_guidance("use acme here", (4, 8), Some(&src)), None);
        assert_eq!(
            sibling_guidance("use acme-repo here", (4, 8), Some(&src)),
            None
        );
    }

    #[test]
    fn check_keep_surfaces_detects_undeclared_siblings_dependencies_and_stale() {
        let src = source_id();
        let surfaces = vec![
            (
                "src/app.ts".to_owned(),
                "content".to_owned(),
                format!(
                    "import \"{KEPT}\"; import \"@acme/widget-more\"; const x = \"acme-cli-2\";"
                ),
            ),
            (
                "src/bin.rs".to_owned(),
                "content".to_owned(),
                "env!(\"CARGO_BIN_EXE_acme-core\"); acme_core_extra();".to_owned(),
            ),
        ];
        let check = check_keep_surfaces(
            &surfaces,
            &src,
            &[KEPT.to_owned(), "stale-entry".to_owned()],
            Some(|_: &str, _: &str, _: &str| RewrittenForms {
                tokens: BTreeSet::from(["@acme/widget".to_owned()]),
                literals: BTreeSet::new(),
                matchers: vec![RowTokenMatcher::Conservative {
                    field: "npm_name".to_owned(),
                    value: "@acme/widget".to_owned(),
                }],
            }),
            &["acme-cli.plugin".to_owned()],
            &["acme-core-macros".to_owned()],
        );
        let tokens: BTreeSet<&str> = check.undeclared.iter().map(|u| u.token.as_str()).collect();
        assert!(tokens.contains("@acme/widget-more"));
        assert!(tokens.contains("acme-cli-2"));
        assert!(tokens.contains("acme_core_extra"));
        assert!(tokens.contains("acme-cli.plugin"));
        assert!(tokens.contains("acme-core-macros"));
        assert!(!tokens.contains("CARGO_BIN_EXE_acme-core"));
        assert_eq!(check.stale, vec!["stale-entry"]);

        let rendered = render_undeclared(&check.undeclared, &src);
        assert!(rendered.contains("undeclared name(s)"));
        assert!(rendered.contains("keep_names = [\"@acme/widget-more\"]"));
        let stale_lines = render_stale(&check.stale);
        assert_eq!(
            stale_lines,
            vec![
                "warning: keep_names entry 'stale-entry' is stale: it occurs nowhere on the rewrite surface"
            ]
        );
    }

    #[test]
    fn matchers_substring_keep_checks_and_render_edge_cases() {
        let src = source_id();
        // Exercise RowTokenMatcher Conservative + Substring, find_outside_kept empty/Substring,
        // literal_occurs empty/no-kept, and splice_outside_kept shifting a later kept span.
        let m_cons = RowTokenMatcher::Conservative {
            field: "app_name".to_owned(),
            value: "acmeapp".to_owned(),
        };
        let m_sub = RowTokenMatcher::Substring {
            value: "acme".to_owned(),
        };
        assert!(m_cons.matches_exact_span("use acmeapp now", (4, 11)));
        assert!(!m_cons.matches_exact_span("use acmeappx now", (4, 11)));
        assert!(m_sub.matches_exact_span("use acmeapp now", (4, 8)));

        assert_eq!(
            find_outside_kept(
                "x acmeapp y",
                "app_name",
                "acmeapp",
                MatchMode::Boundary,
                &[]
            ),
            vec![(2, 9)]
        );
        assert_eq!(
            find_outside_kept(
                "acme_a @acme/widget-extra acme_b",
                "owner",
                "acme",
                MatchMode::Substring,
                &[(7, 25)]
            ),
            vec![(0, 4), (26, 30)]
        );
        assert!(!literal_occurs("abc", "", &[]));
        assert!(literal_occurs("abc", "b", &[]));
        assert!(kept_spans("abc", &[String::new()]).is_empty());

        let (spliced, shifted) = splice_outside_kept("old kept", &[(0, 3)], "longer", &[(4, 8)]);
        assert_eq!(spliced, "longer kept");
        assert_eq!(shifted, vec![(7, 11)]);

        // Sibling guidance without source & JSON escaping for quotes/control chars.
        assert_eq!(
            sibling_guidance("foo-bar", (0, 3), None).as_deref(),
            Some("keep_names = [\"foo-bar\"]")
        );

        // Empty identity without node/cargo names returns empty check.
        let mut bare_src = src.clone();
        bare_src.npm_name = None;
        bare_src.cli_name = None;
        bare_src.cargo_names.clear();
        let empty_chk = check_keep_surfaces::<fn(&str, &str, &str) -> RewrittenForms>(
            &[("a.txt".to_owned(), "content".to_owned(), "hello".to_owned())],
            &bare_src,
            &[],
            None,
            &[],
            &[],
        );
        assert!(empty_chk.undeclared.is_empty() && empty_chk.stale.is_empty());

        // Exercise camelCase sibling, unscoped @other/widget sibling, bare rewritten token exemption,
        // exempt_other_case on Cargo fields, literal_spans exemption, and dependency exemptions.
        let mut unscoped = src.clone();
        unscoped.npm_name = Some("tsc".to_owned());
        unscoped.cli_name = None;
        unscoped.cargo_names = BTreeMap::from([("core".to_owned(), "acme-core".to_owned())]);
        let surfaces = vec![(
            "src/file.rs".to_owned(),
            "content".to_owned(),
            "tscConfig @other/tsc -tsc- ACME-CORE-x tsc_lit".to_owned(),
        )];
        let chk = check_keep_surfaces(
            &surfaces,
            &unscoped,
            &[],
            Some(|_: &str, _: &str, _: &str| RewrittenForms {
                tokens: BTreeSet::from(["acme-cli.rewritten".to_owned()]),
                literals: BTreeSet::from(["tsc_lit".to_owned(), String::new()]),
                matchers: vec![
                    RowTokenMatcher::Conservative {
                        field: "owner".to_owned(),
                        value: "tsc".to_owned(),
                    },
                    RowTokenMatcher::Substring {
                        value: "ACME-CORE".to_owned(),
                    },
                ],
            }),
            &["tsc.ext".to_owned()],
            &[
                "acme-core-extra".to_owned(),
                "acme-cli.rewritten".to_owned(),
            ],
        );
        let found_tokens: BTreeSet<&str> =
            chk.undeclared.iter().map(|u| u.token.as_str()).collect();
        assert!(found_tokens.contains("tscConfig"));
        assert!(found_tokens.contains("@other/tsc"));
        assert!(!found_tokens.contains("-tsc-"));
        assert!(!found_tokens.contains("tsc_lit"));
        assert!(!found_tokens.contains("ACME-CORE-x"));

        // render_undeclared: >20 findings truncation, non-printable path, identity spelling,
        // contained source name, and npm/cli-only header.
        let mut many: Vec<super::UndeclaredName> = (0..22)
            .map(|i| super::UndeclaredName {
                value: None,
                path: if i == 0 {
                    "bad\x07path".to_owned()
                } else {
                    format!("f{i}.ts")
                },
                where_found: "content".to_owned(),
                field: "npm_name".to_owned(),
                token: match i {
                    0 => "acme-repo".to_owned(),
                    1 => "widget-extra@acme/widget".to_owned(),
                    _ => format!("@acme/widget-sib-{i}"),
                },
            })
            .collect();
        let report = render_undeclared(&many, &src);
        assert!(report.contains("npm_name or cli_name"));
        assert!(report.contains("source identity value that no row rewrites here"));
        assert!(report.contains("contains the source npm_name"));
        assert!(report.contains("and 2 more"));
        many.truncate(1);
        assert!(!render_undeclared(&many, &src).contains("and "));
    }
}
