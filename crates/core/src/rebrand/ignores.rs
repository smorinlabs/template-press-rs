//! Source-coordinate, occurrence-pinned, self-policing ignores for `press verify`.
//!
//! Ported from `template_press.rebrand.ignores` (Task 8). Maps sandbox findings back to
//! source coordinates via fixpoint reverse prefix translation, enforces fail-closed
//! disambiguation when an ignore matches `>= 2` findings, and flags zero-match non-forced
//! ignores as stale drift.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::clean::py_repr;
use super::identity::ValidationError;
use super::verifier::Finding;

/// One source-anchored suppression rule from `[[verify.ignore]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ignore {
    /// Identity field name to match (at least one of `field` / `value` is required).
    pub field: Option<String>,
    /// Literal source value to match.
    pub value: Option<String>,
    /// Target-relative POSIX path in SOURCE coordinates.
    pub file: String,
    /// Substring required on the source line (content) or source path (line-less).
    pub anchor: String,
    /// Optional 1-based source line number.
    pub line: Option<usize>,
    /// Optional 0-based occurrence index within `(src_path, field, value, line)`.
    pub ordinal: Option<usize>,
    /// When `true`, a zero-match ignore is not reported as stale.
    pub force: bool,
    /// Human rationale for the suppression.
    pub reason: String,
}

impl Ignore {
    /// Construct and validate a source-anchored ignore rule.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors Python Ignore dataclass fields directly"
    )]
    pub fn new(
        field: Option<String>,
        value: Option<String>,
        file: String,
        anchor: String,
        line: Option<usize>,
        ordinal: Option<usize>,
        force: bool,
        reason: String,
    ) -> Result<Self, ValidationError> {
        if field.is_none() && value.is_none() {
            return Err(ValidationError::new(format!(
                "ignore must pin at least one of field/value (file={}, anchor={})",
                py_repr(&file),
                py_repr(&anchor)
            )));
        }
        Ok(Self {
            field,
            value,
            file,
            anchor,
            line,
            ordinal,
            force,
            reason,
        })
    }
}

fn is_path_prefix(prefix: &str, path: &str) -> bool {
    path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

fn path_depth(posix: &str) -> usize {
    posix.split('/').filter(|p| !p.is_empty()).count()
}

fn reverse_once(path: &str, renamed: &[(String, String)]) -> String {
    let mut best: Option<(usize, &str, &str)> = None;
    for (old_prefix, new_prefix) in renamed {
        if is_path_prefix(new_prefix, path) {
            let depth = path_depth(new_prefix);
            if best.is_none_or(|(best_depth, _, _)| depth > best_depth) {
                best = Some((depth, old_prefix.as_str(), new_prefix.as_str()));
            }
        }
    }
    match best {
        None => path.to_owned(),
        Some((_, old_prefix, new_prefix)) => format!("{old_prefix}{}", &path[new_prefix.len()..]),
    }
}

/// Build a sandbox-path -> source-path reverse mapper from `ApplyReport.renamed`.
///
/// Applies reverse longest-component-count prefix substitution to a fixpoint, bounded to
/// `renamed.len() + 1` passes (returns `Err(ValidationError)` if it fails to converge).
pub fn build_forward_map(
    renamed: &[(String, String)],
) -> impl Fn(&str) -> Result<String, ValidationError> + use<> {
    let owned: Vec<(String, String)> = renamed.to_vec();
    move |path: &str| {
        let mut current = path.to_owned();
        let limit = owned.len() + 1;
        for _ in 0..limit {
            let next = reverse_once(&current, &owned);
            if next == current {
                return Ok(current);
            }
            current = next;
        }
        Err(ValidationError::new(format!(
            "forward map did not converge for {} after {limit} passes (rename map: {owned:?})",
            py_repr(path)
        )))
    }
}

fn occurrence_indices(findings: &[Finding], src_paths: &[String]) -> Vec<usize> {
    let mut groups: BTreeMap<(&str, &str, &str, Option<usize>), Vec<usize>> = BTreeMap::new();
    for (idx, finding) in findings.iter().enumerate() {
        groups
            .entry((
                src_paths[idx].as_str(),
                finding.field.as_str(),
                finding.value.as_str(),
                finding.line,
            ))
            .or_default()
            .push(idx);
    }
    let mut indices = vec![0usize; findings.len()];
    for ((_, _, _, line), mut members) in groups {
        if line.is_some() {
            members.sort_by_key(|&i| (findings[i].col.unwrap_or(0), i));
        }
        for (occ, idx) in members.into_iter().enumerate() {
            indices[idx] = occ;
        }
    }
    indices
}

fn anchor_matches<SL>(
    ignore: &Ignore,
    finding: &Finding,
    src_path: &str,
    source_line: &mut SL,
) -> bool
where
    SL: FnMut(&str, usize) -> Option<String>,
{
    match finding.line {
        None => src_path.contains(&ignore.anchor),
        Some(line_no) => source_line(src_path, line_no)
            .is_some_and(|line_text| line_text.contains(&ignore.anchor)),
    }
}

fn format_opt_usize(v: Option<usize>) -> String {
    v.map_or_else(|| "None".to_owned(), |n| n.to_string())
}

/// Apply source-anchored ignores to raw verifier findings; returns `(surviving, stale)`.
///
/// Fails closed with [`ValidationError`] if any ignore matches `>= 2` findings.
pub fn apply_ignores<FM, SL>(
    findings: &[Finding],
    ignores: &[Ignore],
    mut forward_map: FM,
    mut source_line: SL,
) -> Result<(Vec<Finding>, Vec<Ignore>), ValidationError>
where
    FM: FnMut(&str) -> Result<String, ValidationError>,
    SL: FnMut(&str, usize) -> Option<String>,
{
    let mut src_paths = Vec::with_capacity(findings.len());
    for finding in findings {
        src_paths.push(forward_map(&finding.path)?);
    }
    let occ = occurrence_indices(findings, &src_paths);

    let mut suppressed = BTreeSet::new();
    let mut matched_counts = vec![0usize; ignores.len()];

    for (j, ignore) in ignores.iter().enumerate() {
        let mut matches = Vec::new();
        for (i, finding) in findings.iter().enumerate() {
            let src_path = &src_paths[i];
            if ignore.file != *src_path {
                continue;
            }
            if let Some(ref field) = ignore.field
                && field != &finding.field
            {
                continue;
            }
            if let Some(ref value) = ignore.value
                && value != &finding.value
            {
                continue;
            }
            if let Some(line) = ignore.line
                && Some(line) != finding.line
            {
                continue;
            }
            if let Some(ordinal) = ignore.ordinal
                && ordinal != occ[i]
            {
                continue;
            }
            if !anchor_matches(ignore, finding, src_path, &mut source_line) {
                continue;
            }
            matches.push(i);
        }
        if matches.len() >= 2 {
            return Err(ValidationError::new(format!(
                "ambiguous ignore matches {} findings (file={}, anchor={}, line={}, ordinal={}); \
                 pin an ordinal to disambiguate",
                matches.len(),
                py_repr(&ignore.file),
                py_repr(&ignore.anchor),
                format_opt_usize(ignore.line),
                format_opt_usize(ignore.ordinal),
            )));
        }
        matched_counts[j] = matches.len();
        suppressed.extend(matches);
    }

    let surviving = findings
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (!suppressed.contains(&i)).then_some(f.clone()))
        .collect();
    let stale = ignores
        .iter()
        .enumerate()
        .filter_map(|(j, ig)| (matched_counts[j] == 0 && !ig.force).then_some(ig.clone()))
        .collect();
    Ok((surviving, stale))
}

#[cfg(test)]
mod tests {
    use super::{Ignore, apply_ignores, build_forward_map};
    use crate::rebrand::verifier::Finding;

    fn sample_finding(path: &str, line: Option<usize>, col: Option<usize>) -> Finding {
        Finding {
            path: path.to_owned(),
            field: "app_name".to_owned(),
            value: "dw".to_owned(),
            where_kind: if line.is_some() {
                "content".to_owned()
            } else {
                "filename".to_owned()
            },
            line,
            col,
            context: "dw and dw".to_owned(),
            note: None,
        }
    }

    #[test]
    fn forward_map_handles_multipass_chains_and_detects_cycles() {
        let renames = vec![
            ("src/demo_widget".to_owned(), "src/synth".to_owned()),
            (
                "src/synth/demo_widget_cli.py".to_owned(),
                "src/synth/synth_cli.py".to_owned(),
            ),
        ];
        let f = build_forward_map(&renames);
        assert_eq!(
            f("src/synth/synth_cli.py").expect("chain"),
            "src/demo_widget/demo_widget_cli.py"
        );
        assert_eq!(
            f("src/synth_other/a.py").expect("prefix boundary"),
            "src/synth_other/a.py"
        );

        let cycle = vec![
            ("a".to_owned(), "b".to_owned()),
            ("b".to_owned(), "a".to_owned()),
        ];
        let fc = build_forward_map(&cycle);
        assert!(fc("a/file").is_err());
    }

    #[test]
    fn apply_ignores_pins_occurrences_refuses_ambiguity_and_flags_staleness() {
        assert!(
            Ignore::new(
                None,
                None,
                "a.txt".to_owned(),
                "x".to_owned(),
                None,
                None,
                false,
                "r".to_owned()
            )
            .is_err()
        );
        let findings = vec![
            sample_finding("src/synth/a.py", Some(5), Some(7)),
            sample_finding("src/synth/a.py", Some(5), Some(0)),
            sample_finding("src/synth/dw.bin", None, None),
        ];
        let f = build_forward_map(&[("src/demo".to_owned(), "src/synth".to_owned())]);

        // Unpinned ordinal matching both occurrences on line 5 is ambiguous -> error.
        let ambig = Ignore::new(
            Some("app_name".to_owned()),
            None,
            "src/demo/a.py".to_owned(),
            "dw".to_owned(),
            Some(5),
            None,
            false,
            "ambig".to_owned(),
        )
        .expect("ig");
        assert!(
            apply_ignores(&findings, &[ambig], &f, |_, _| Some("dw and dw".to_owned())).is_err()
        );

        // Pin ordinal 0 (which is col 0, even though col 7 came first in scan order!), path-anchored ignore, stale, and forced.
        let pin0 = Ignore::new(
            Some("app_name".to_owned()),
            Some("dw".to_owned()),
            "src/demo/a.py".to_owned(),
            "dw".to_owned(),
            Some(5),
            Some(0),
            false,
            "first".to_owned(),
        )
        .expect("pin0");
        let lineless = Ignore::new(
            None,
            Some("dw".to_owned()),
            "src/demo/dw.bin".to_owned(),
            "dw.bin".to_owned(),
            None,
            None,
            false,
            "bin".to_owned(),
        )
        .expect("lineless");
        let stale_ig = Ignore::new(
            Some("owner".to_owned()),
            None,
            "src/demo/a.py".to_owned(),
            "missing".to_owned(),
            Some(5),
            None,
            false,
            "stale".to_owned(),
        )
        .expect("stale");
        let forced_ig = Ignore::new(
            Some("owner".to_owned()),
            None,
            "src/demo/a.py".to_owned(),
            "missing".to_owned(),
            Some(5),
            None,
            true,
            "forced".to_owned(),
        )
        .expect("forced");

        let (surviving, stale) = apply_ignores(
            &findings,
            &[pin0, lineless, stale_ig, forced_ig],
            &f,
            |path, line| (path == "src/demo/a.py" && line == 5).then(|| "dw and dw".to_owned()),
        )
        .expect("apply");
        assert_eq!(surviving.len(), 1);
        assert_eq!(surviving[0].col, Some(7));
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].reason, "stale");
    }
}
