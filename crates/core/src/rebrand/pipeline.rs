//! Pure validation for the ordered rebrand substitution pipeline.
//!
//! Ported from `template_press.rebrand.pipeline`. Knows nothing about repositories or
//! configuration parsing: its inputs are already-rendered source-to-destination candidates
//! plus the target's initial POSIX relative paths.

use std::collections::{BTreeMap, BTreeSet};

use super::identity::{ValidationError, find_token_span_from, occurs, replace_token};
use super::keep_names::{
    Span, component_kept_spans, disjoint_matches, loses_kept_name, splice_outside_kept,
};
use super::pathing::fnmatch_case;

/// Termination budget shared by pre-write validation and runtime rename loops.
///
/// The runtime loop needs one final no-op pass to prove fixpoint, so 31 mutating passes
/// are the largest accepted pipeline.
pub const MAX_RENAME_PASSES: usize = 32;

/// Matching algorithm used by a substitution candidate or hunt policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatcherKind {
    /// Boundary-safe conservative token matcher (`identity::occurs` / `replace_token`).
    Conservative,
    /// Exact literal substring matcher (`str::contains` / `str::replace`).
    Literal,
    /// Case/separator-agnostic paranoid verifier matcher (`matcher::find_occurrences`).
    Paranoid,
}

impl MatcherKind {
    /// Wire string representation matching Python's `MatcherKind` literal.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Literal => "literal",
            Self::Paranoid => "paranoid",
        }
    }
}

/// All inputs that determine whether one candidate matches text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MatcherSpec {
    /// Algorithm family.
    pub algorithm: MatcherKind,
    /// Identity field name (`None` for literal `[[replace]]` rules).
    pub identity_field: Option<String>,
    /// Whether plain substring matching is enabled for this identity field.
    pub substring: bool,
}

/// One rendered rewrite candidate accepted by [`validate_pipeline`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineCandidate {
    /// Stable row identifier (e.g. `"replace:1"` or `"identity:app_name"`).
    pub row_id: String,
    /// Rendered source string.
    pub from_value: String,
    /// Rendered destination string.
    pub to_value: String,
    /// Surfaces this row rewrites (`"content"`, `"path"`, `"symlink"`).
    pub rewrite_surfaces: BTreeSet<String>,
    /// Matcher specification.
    pub matcher: MatcherSpec,
    /// Optional POSIX glob file scopes (empty matches every path).
    pub files: Vec<String>,
    /// Human-readable provenance tags.
    pub provenance: Vec<String>,
    /// Optional family tag (`Some("display_name")`) whose first entry wins on same-source collision.
    pub ambiguity_family: Option<String>,
}

/// A destination value that no changing identity candidate may rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StabilitySink {
    /// Identifier of the destination sink (e.g. `"destination:app_name"`).
    pub sink_id: String,
    /// Destination value that must remain untouched by every identity row.
    pub value: String,
    /// Provenance labels for diagnostics.
    pub provenance: Vec<String>,
}

fn describe(candidate: &PipelineCandidate) -> String {
    let prov = if candidate.provenance.is_empty() {
        "unknown provenance".to_owned()
    } else {
        candidate.provenance.join(", ")
    };
    format!("{} [{prov}]", candidate.row_id)
}

fn describe_sink(sink: &StabilitySink) -> String {
    let prov = if sink.provenance.is_empty() {
        "unknown provenance".to_owned()
    } else {
        sink.provenance.join(", ")
    };
    format!("{} [{prov}]", sink.sink_id)
}

fn matches_candidate(candidate: &PipelineCandidate, text: &str) -> Result<bool, ValidationError> {
    let spec = &candidate.matcher;
    if spec.algorithm == MatcherKind::Literal {
        return Ok(text.contains(&candidate.from_value));
    }
    let Some(ref field) = spec.identity_field else {
        return Err(ValidationError::new(format!(
            "candidate {} has {} matcher without an identity field",
            describe(candidate),
            spec.algorithm.as_str()
        )));
    };
    let subs = if spec.substring {
        BTreeSet::from([field.clone()])
    } else {
        BTreeSet::new()
    };
    occurs(text, field, &candidate.from_value, &subs)
}

fn replace_candidate(candidate: &PipelineCandidate, text: &str) -> Result<String, ValidationError> {
    let spec = &candidate.matcher;
    if spec.algorithm == MatcherKind::Literal || spec.substring {
        return Ok(text.replace(&candidate.from_value, &candidate.to_value));
    }
    let Some(ref field) = spec.identity_field else {
        return Err(ValidationError::new(format!(
            "candidate {} has {} matcher without an identity field",
            describe(candidate),
            spec.algorithm.as_str()
        )));
    };
    replace_token(text, field, &candidate.from_value, &candidate.to_value)
}

fn replace_outside_kept(
    candidate: &PipelineCandidate,
    text: &str,
    kept: &[Span],
) -> Result<(String, Vec<Span>), ValidationError> {
    let spec = &candidate.matcher;
    let spans = if spec.algorithm == MatcherKind::Literal || spec.substring {
        disjoint_matches(text, kept, |t, pos| {
            t.get(pos..)
                .and_then(|s| s.find(&candidate.from_value))
                .map(|rel| (pos + rel, pos + rel + candidate.from_value.len()))
        })
    } else {
        let Some(ref field) = spec.identity_field else {
            return Err(ValidationError::new(format!(
                "candidate {} has {} matcher without an identity field",
                describe(candidate),
                spec.algorithm.as_str()
            )));
        };
        let mut first_err: Option<ValidationError> = None;
        let found = disjoint_matches(text, kept, |t, pos| {
            if first_err.is_some() {
                return None;
            }
            match find_token_span_from(t, field, &candidate.from_value, pos) {
                Ok(span) => span,
                Err(err) => {
                    first_err = Some(err);
                    None
                }
            }
        });
        if let Some(err) = first_err {
            return Err(err);
        }
        found
    };
    Ok(splice_outside_kept(text, &spans, &candidate.to_value, kept))
}

fn is_exact_scope(files: &[String]) -> bool {
    !files.is_empty() && files.iter().all(|item| !item.contains(['*', '?', '[']))
}

fn rewrite_scopes_overlap(left: &PipelineCandidate, right: &PipelineCandidate) -> bool {
    if left.files.is_empty() || right.files.is_empty() {
        return true;
    }
    if !(is_exact_scope(&left.files) && is_exact_scope(&right.files)) {
        return true;
    }
    let left_set: BTreeSet<&str> = left.files.iter().map(String::as_str).collect();
    right.files.iter().any(|f| left_set.contains(f.as_str()))
}

fn scope_matches(candidate: &PipelineCandidate, path: &str) -> bool {
    candidate.files.is_empty()
        || candidate
            .files
            .iter()
            .any(|pattern| fnmatch_case(path, pattern))
}

fn shared_surfaces(left: &PipelineCandidate, right: &PipelineCandidate) -> BTreeSet<String> {
    left.rewrite_surfaces
        .intersection(&right.rewrite_surfaces)
        .cloned()
        .collect()
}

fn normalize(candidates: &[PipelineCandidate]) -> Result<Vec<PipelineCandidate>, ValidationError> {
    let active: Vec<&PipelineCandidate> = candidates
        .iter()
        .filter(|item| item.from_value != item.to_value)
        .collect();
    for item in &active {
        if !item.rewrite_surfaces.contains("path") {
            continue;
        }
        if item.from_value.contains(['/', '\\']) {
            return Err(ValidationError::new(format!(
                "path component source is structurally unsafe for {}: {:?}",
                describe(item),
                item.from_value
            )));
        }
        if item.to_value.is_empty()
            || matches!(item.to_value.as_str(), "." | "..")
            || item.to_value.contains(['/', '\\'])
        {
            return Err(ValidationError::new(format!(
                "path component destination is structurally unsafe for {}: {:?}",
                describe(item),
                item.to_value
            )));
        }
    }

    let mut normalized: Vec<PipelineCandidate> = Vec::with_capacity(active.len());
    for item in active {
        let display_winner = normalized.iter().any(|prior| {
            item.ambiguity_family.is_some()
                && prior.ambiguity_family == item.ambiguity_family
                && prior.from_value == item.from_value
                && prior.to_value != item.to_value
        });
        if display_winner {
            continue;
        }
        let dup_idx = normalized.iter().position(|prior| {
            prior.from_value == item.from_value
                && prior.to_value == item.to_value
                && prior.rewrite_surfaces == item.rewrite_surfaces
                && prior.matcher == item.matcher
                && prior.files == item.files
                && prior.ambiguity_family == item.ambiguity_family
        });
        if let Some(idx) = dup_idx {
            let prior = &mut normalized[idx];
            for prov in &item.provenance {
                if !prior.provenance.contains(prov) {
                    prior.provenance.push(prov.clone());
                }
            }
        } else {
            normalized.push(item.clone());
        }
    }
    Ok(normalized)
}

fn validate_ambiguity(
    candidates: &[PipelineCandidate],
    target_paths_known: bool,
) -> Result<(), ValidationError> {
    for (index, left) in candidates.iter().enumerate() {
        for right in &candidates[index + 1..] {
            let shared = shared_surfaces(left, right);
            if shared.is_empty()
                || left.from_value != right.from_value
                || left.to_value == right.to_value
            {
                continue;
            }
            if left.row_id.starts_with("replace:") != right.row_id.starts_with("replace:") {
                continue;
            }
            if shared.len() == 1
                && shared.contains("content")
                && !rewrite_scopes_overlap(left, right)
            {
                continue;
            }
            if shared.contains("path")
                && target_paths_known
                && is_exact_scope(&left.files)
                && is_exact_scope(&right.files)
                && !rewrite_scopes_overlap(left, right)
            {
                continue;
            }
            return Err(ValidationError::new(format!(
                "same source {:?} has different destinations for {} ({:?}) and {} ({:?})",
                left.from_value,
                describe(left),
                left.to_value,
                describe(right),
                right.to_value
            )));
        }
    }
    Ok(())
}

fn path_graph(
    candidates: &[PipelineCandidate],
    target_paths_known: bool,
) -> Result<Vec<BTreeSet<usize>>, ValidationError> {
    let mut graph = vec![BTreeSet::new(); candidates.len()];
    for (producer_index, producer) in candidates.iter().enumerate() {
        if !producer.rewrite_surfaces.contains("path") {
            continue;
        }
        for (receiver_index, receiver) in candidates.iter().enumerate() {
            if !receiver.rewrite_surfaces.contains("path") {
                continue;
            }
            if target_paths_known
                && is_exact_scope(&producer.files)
                && is_exact_scope(&receiver.files)
                && !rewrite_scopes_overlap(producer, receiver)
            {
                continue;
            }
            if matches_candidate(receiver, &producer.to_value)? {
                graph[producer_index].insert(receiver_index);
            }
        }
    }
    Ok(graph)
}

fn find_cycle(graph: &[BTreeSet<usize>]) -> Option<Vec<usize>> {
    fn visit(
        node: usize,
        graph: &[BTreeSet<usize>],
        visited: &mut BTreeSet<usize>,
        active: &mut BTreeSet<usize>,
        stack: &mut Vec<usize>,
    ) -> Option<Vec<usize>> {
        visited.insert(node);
        stack.push(node);
        active.insert(node);
        for &neighbor in &graph[node] {
            if neighbor == node {
                continue;
            }
            if !visited.contains(&neighbor) {
                if let Some(cycle) = visit(neighbor, graph, visited, active, stack) {
                    return Some(cycle);
                }
            } else if active.contains(&neighbor) {
                let start = stack.iter().position(|&n| n == neighbor).unwrap_or(0);
                return Some(stack[start..].to_vec());
            }
        }
        active.remove(&node);
        stack.pop();
        None
    }

    let mut visited = BTreeSet::new();
    let mut active = BTreeSet::new();
    let mut stack = Vec::new();
    for node in 0..graph.len() {
        if !visited.contains(&node)
            && let Some(cycle) = visit(node, graph, &mut visited, &mut active, &mut stack)
        {
            return Some(cycle);
        }
    }
    None
}

fn validate_dependencies(
    candidates: &[PipelineCandidate],
    target_paths_known: bool,
) -> Result<(), ValidationError> {
    for (producer_index, producer) in candidates.iter().enumerate() {
        if !producer.rewrite_surfaces.contains("content") {
            continue;
        }
        if matches_candidate(producer, &producer.to_value)? {
            return Err(ValidationError::new(format!(
                "stale-source emission: {} emits its own source in {:?}; \
                 press in two steps via an intermediate identity",
                describe(producer),
                producer.to_value
            )));
        }
        for (receiver_index, receiver) in candidates.iter().enumerate() {
            if receiver_index == producer_index || !receiver.rewrite_surfaces.contains("content") {
                continue;
            }
            if !rewrite_scopes_overlap(producer, receiver) {
                continue;
            }
            if producer_index < receiver_index
                && producer.from_value != receiver.from_value
                && matches_candidate(producer, &receiver.from_value)?
                && replace_candidate(producer, &receiver.from_value)? != receiver.to_value
            {
                return Err(ValidationError::new(format!(
                    "nested rendered source: {}'s source {:?} matches inside {}'s \
                     source {:?}, and {} runs first \u{2014} {} would never see an intact \
                     occurrence to rewrite; press in two steps via an intermediate identity",
                    describe(producer),
                    producer.from_value,
                    describe(receiver),
                    receiver.from_value,
                    describe(producer),
                    describe(receiver)
                )));
            }
            if producer_index < receiver_index && matches_candidate(receiver, &producer.to_value)? {
                return Err(ValidationError::new(format!(
                    "ordered content dependency: {} emits {:?}, which is consumed by {}",
                    describe(producer),
                    producer.to_value,
                    describe(receiver)
                )));
            }
            if producer_index > receiver_index && matches_candidate(receiver, &producer.to_value)? {
                return Err(ValidationError::new(format!(
                    "stale-source emission: {} emits the earlier source of {} in {:?}; \
                     press in two steps via an intermediate identity",
                    describe(producer),
                    describe(receiver),
                    producer.to_value
                )));
            }
        }
    }

    let graph = path_graph(candidates, target_paths_known)?;
    if let Some(cycle) = find_cycle(&graph) {
        let details = cycle
            .iter()
            .map(|&idx| describe(&candidates[idx]))
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(ValidationError::new(format!(
            "path dependency cycle: {details}"
        )));
    }
    for (producer_index, receivers) in graph.iter().enumerate() {
        if let Some(&receiver_index) = receivers.first() {
            return Err(ValidationError::new(format!(
                "path dependency: {} emits {:?}, which is consumed by {}",
                describe(&candidates[producer_index]),
                candidates[producer_index].to_value,
                describe(&candidates[receiver_index])
            )));
        }
    }
    Ok(())
}

fn validate_symlink_dependencies(candidates: &[PipelineCandidate]) -> Result<(), ValidationError> {
    for (producer_index, producer) in candidates.iter().enumerate() {
        if !producer.rewrite_surfaces.contains("symlink") {
            continue;
        }
        for (receiver_index, receiver) in candidates.iter().enumerate() {
            if receiver_index == producer_index || !receiver.rewrite_surfaces.contains("symlink") {
                continue;
            }
            if !rewrite_scopes_overlap(producer, receiver) {
                continue;
            }
            if producer_index < receiver_index
                && producer.from_value != receiver.from_value
                && matches_candidate(producer, &receiver.from_value)?
                && replace_candidate(producer, &receiver.from_value)? != receiver.to_value
            {
                return Err(ValidationError::new(format!(
                    "nested rendered source in symlink targets: {}'s source {:?} \
                     matches inside {}'s source {:?}, and {} runs first \u{2014} {} \
                     would never see an intact occurrence to rewrite; press in two \
                     steps via an intermediate identity",
                    describe(producer),
                    producer.from_value,
                    describe(receiver),
                    receiver.from_value,
                    describe(producer),
                    describe(receiver)
                )));
            }
            if producer_index < receiver_index && matches_candidate(receiver, &producer.to_value)? {
                return Err(ValidationError::new(format!(
                    "ordered symlink dependency: {} emits {:?}, which is consumed by {}",
                    describe(producer),
                    producer.to_value,
                    describe(receiver)
                )));
            }
            if producer_index > receiver_index && matches_candidate(receiver, &producer.to_value)? {
                return Err(ValidationError::new(format!(
                    "stale-source emission in symlink targets: {} emits the earlier \
                     source of {} in {:?}; press in two steps via an intermediate identity",
                    describe(producer),
                    describe(receiver),
                    producer.to_value
                )));
            }
        }
    }
    Ok(())
}

fn validate_stability_sinks(
    candidates: &[PipelineCandidate],
    sinks: &[StabilitySink],
) -> Result<(), ValidationError> {
    for candidate in candidates {
        if !candidate.row_id.starts_with("identity:") {
            continue;
        }
        for sink in sinks {
            if matches_candidate(candidate, &sink.value)? {
                return Err(ValidationError::new(format!(
                    "destination stability conflict: {} would rewrite {} value {:?}; \
                     press in two steps via an intermediate identity",
                    describe(candidate),
                    describe_sink(sink),
                    sink.value
                )));
            }
        }
    }
    Ok(())
}

fn push_unique_candidate<'a>(list: &mut Vec<&'a PipelineCandidate>, row: &'a PipelineCandidate) {
    if !list.iter().any(|existing| existing.row_id == row.row_id) {
        list.push(row);
    }
}

fn validate_target_paths(
    candidates: &[PipelineCandidate],
    initial_paths: &[String],
    initial_symlink_paths: &BTreeSet<String>,
    keep_names: &[String],
) -> Result<(), ValidationError> {
    let path_rows: Vec<&PipelineCandidate> = candidates
        .iter()
        .filter(|item| item.rewrite_surfaces.contains("path"))
        .collect();
    if path_rows.is_empty() {
        return Ok(());
    }
    let mut assignments: BTreeMap<String, (String, &PipelineCandidate)> = BTreeMap::new();
    let mut current_by_initial: BTreeMap<String, String> = initial_paths
        .iter()
        .map(|initial| (initial.clone(), initial.clone()))
        .collect();
    let initially_active: BTreeMap<String, BTreeSet<String>> = initial_paths
        .iter()
        .map(|initial| {
            let active = path_rows
                .iter()
                .filter(|row| scope_matches(row, initial))
                .map(|row| row.row_id.clone())
                .collect();
            (initial.clone(), active)
        })
        .collect();
    let mut movers_by_initial: BTreeMap<String, Vec<&PipelineCandidate>> = initial_paths
        .iter()
        .map(|initial| (initial.clone(), Vec::new()))
        .collect();

    let mut initial_state: Vec<String> = current_by_initial.values().cloned().collect();
    initial_state.sort();
    let mut seen_states: BTreeSet<Vec<String>> = BTreeSet::from([initial_state]);

    for _pass_index in 0..MAX_RENAME_PASSES {
        let mut pass_moves: BTreeMap<String, (String, Vec<&PipelineCandidate>)> = BTreeMap::new();
        let mut pass_destinations: BTreeMap<String, (String, &PipelineCandidate)> = BTreeMap::new();
        let mut deferred_by_initial: BTreeMap<String, Vec<&PipelineCandidate>> = BTreeMap::new();

        let mut ordered_items: Vec<(String, String)> = current_by_initial
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        ordered_items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

        for (initial, current) in ordered_items {
            let active_rows: Vec<&PipelineCandidate> = path_rows
                .iter()
                .copied()
                .filter(|row| scope_matches(row, &current))
                .collect();
            let original_parts: Vec<&str> = current.split('/').collect();
            let mut parts: Vec<String> = original_parts.iter().map(|s| (*s).to_owned()).collect();
            let mut change_rows: BTreeMap<usize, Vec<&PipelineCandidate>> = BTreeMap::new();
            let mut kept_by_component: Vec<Vec<Span>> = (0..original_parts.len())
                .map(|idx| component_kept_spans(&original_parts, idx, keep_names))
                .collect();

            for &row in &active_rows {
                for (comp_idx, component) in parts.iter_mut().enumerate() {
                    if comp_idx == 0 && component == "press" {
                        continue;
                    }
                    let rewritten = if !kept_by_component[comp_idx].is_empty() {
                        let (updated, shifted) =
                            replace_outside_kept(row, component, &kept_by_component[comp_idx])?;
                        kept_by_component[comp_idx] = shifted;
                        updated
                    } else {
                        replace_candidate(row, component)?
                    };
                    if rewritten == *component {
                        continue;
                    }
                    change_rows.entry(comp_idx).or_default().push(row);
                    *component = rewritten;
                }
            }

            let mut changing_rows: Vec<&PipelineCandidate> = Vec::new();
            for rows in change_rows.values() {
                for &row in rows {
                    push_unique_candidate(&mut changing_rows, row);
                }
            }
            for row in changing_rows {
                if initially_active[&initial].contains(&row.row_id) {
                    continue;
                }
                let moved_by = movers_by_initial[&initial]
                    .iter()
                    .map(|item| describe(item))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(ValidationError::new(format!(
                    "path dependency: {moved_by} moves {initial:?} into the scope of {}",
                    describe(row)
                )));
            }

            let differing: Vec<usize> = original_parts
                .iter()
                .zip(parts.iter())
                .enumerate()
                .filter_map(|(idx, (before, after))| (*before != after.as_str()).then_some(idx))
                .collect();
            if differing.is_empty() {
                continue;
            }
            let shallowest = differing[0];
            let source_prefix = original_parts[..=shallowest].join("/");
            let mut dest_parts: Vec<&str> = original_parts[..shallowest].to_vec();
            dest_parts.push(&parts[shallowest]);
            let destination_prefix = dest_parts.join("/");
            let applied_rows = &change_rows[&shallowest];

            if let Some((other_source, other_candidate)) =
                pass_destinations.get(&destination_prefix)
                && *other_source != source_prefix
            {
                return Err(ValidationError::new(format!(
                    "converging path prefixes {other_source:?} from {} and {source_prefix:?} \
                     from {} both target {destination_prefix:?} in one rename pass",
                    describe(other_candidate),
                    describe(applied_rows[0])
                )));
            }
            pass_destinations.insert(
                destination_prefix.clone(),
                (source_prefix.clone(), applied_rows[0]),
            );

            if let Some((prior_destination, prior_candidate)) = assignments.get(&source_prefix)
                && *prior_destination != destination_prefix
            {
                return Err(ValidationError::new(format!(
                    "shared prefix {source_prefix:?} has conflicting destinations \
                     {prior_destination:?} from {} and {destination_prefix:?} from {}",
                    describe(prior_candidate),
                    describe(applied_rows[0])
                )));
            }
            assignments.insert(
                source_prefix.clone(),
                (destination_prefix.clone(), applied_rows[0]),
            );

            if let Some((prior_destination, prior_rows)) = pass_moves.get_mut(&source_prefix) {
                if *prior_destination != destination_prefix {
                    return Err(ValidationError::new(format!(
                        "shared prefix {source_prefix:?} has conflicting destinations \
                         {prior_destination:?} from {} and {destination_prefix:?} from {}",
                        describe(prior_rows[0]),
                        describe(applied_rows[0])
                    )));
                }
                for &row in applied_rows {
                    push_unique_candidate(prior_rows, row);
                }
            } else {
                pass_moves.insert(source_prefix, (destination_prefix, applied_rows.clone()));
            }

            let deferred: Vec<&PipelineCandidate> = differing
                .iter()
                .copied()
                .filter(|&comp_idx| comp_idx != shallowest)
                .flat_map(|comp_idx| change_rows[&comp_idx].iter().copied())
                .collect();
            deferred_by_initial.insert(initial, deferred);
        }

        if pass_moves.is_empty() {
            return Ok(());
        }

        let mut sorted_prefixes: Vec<String> = pass_moves.keys().cloned().collect();
        sorted_prefixes.sort_by(|a, b| {
            b.split('/')
                .count()
                .cmp(&a.split('/').count())
                .then_with(|| a.cmp(b))
        });
        for source_prefix in sorted_prefixes {
            let (destination_prefix, move_rows) = &pass_moves[&source_prefix];
            let prefix_slash = format!("{source_prefix}/");
            for (initial, current) in &mut current_by_initial {
                if *current != source_prefix && !current.starts_with(&prefix_slash) {
                    continue;
                }
                let suffix = &current[source_prefix.len()..];
                let moved = format!("{destination_prefix}{suffix}");
                if loses_kept_name(current, &moved, keep_names) {
                    return Err(ValidationError::new(format!(
                        "keep_names: moving {source_prefix:?} to {destination_prefix:?} \
                         would change a kept name in {current:?}"
                    )));
                }
                *current = moved;
                let movers = movers_by_initial.entry(initial.clone()).or_default();
                for &row in move_rows {
                    push_unique_candidate(movers, row);
                }
            }
        }

        let mut destination_initial_by_path: BTreeMap<&str, &str> = BTreeMap::new();
        for (initial, current) in &current_by_initial {
            if let Some(&prior_initial) = destination_initial_by_path.get(current.as_str()) {
                let stationary_symlink = (prior_initial == current
                    && initial_symlink_paths.contains(prior_initial))
                    || (initial == current && initial_symlink_paths.contains(initial));
                if !stationary_symlink {
                    return Err(ValidationError::new(format!(
                        "converging target paths {prior_initial:?} and {initial:?} \
                         both target {current:?}"
                    )));
                }
            } else {
                destination_initial_by_path.insert(current.as_str(), initial.as_str());
            }
        }

        for (initial, deferred_rows) in deferred_by_initial {
            let current = &current_by_initial[&initial];
            for deferred in deferred_rows {
                if scope_matches(deferred, current) {
                    continue;
                }
                let moved_by = movers_by_initial[&initial]
                    .iter()
                    .map(|item| describe(item))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(ValidationError::new(format!(
                    "path dependency: {moved_by} moves {initial:?} out of the scope of {} \
                     before its deeper rename can run",
                    describe(deferred)
                )));
            }
        }

        let mut state: Vec<String> = current_by_initial.values().cloned().collect();
        state.sort();
        if !seen_states.insert(state) {
            let details = path_rows
                .iter()
                .map(|item| describe(item))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ValidationError::new(format!(
                "path dependency cycle for complete target path state: {details}"
            )));
        }
    }

    let details = path_rows
        .iter()
        .map(|item| describe(item))
        .collect::<Vec<_>>()
        .join(", ");
    Err(ValidationError::new(format!(
        "path dependency did not terminate for complete target path state: {details}"
    )))
}

/// Normalize candidates and reject every unstable ordered substitution pipeline.
///
/// `initial_paths = None` fails closed on path-scope relationships; `Some(slice)` provides an
/// authoritative target inventory enabling target-aware proofs.
pub fn validate_pipeline(
    candidates: &[PipelineCandidate],
    initial_paths: Option<&[String]>,
    initial_symlink_paths: &BTreeSet<String>,
    stability_sinks: &[StabilitySink],
    keep_names: &[String],
) -> Result<Vec<PipelineCandidate>, ValidationError> {
    let normalized = normalize(candidates)?;
    let target_paths_known = initial_paths.is_some();
    let target_paths = initial_paths.unwrap_or(&[]);
    validate_ambiguity(&normalized, target_paths_known)?;
    validate_dependencies(&normalized, target_paths_known)?;
    validate_stability_sinks(&normalized, stability_sinks)?;
    validate_target_paths(&normalized, target_paths, initial_symlink_paths, keep_names)?;
    validate_symlink_dependencies(&normalized)?;
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{MatcherKind, MatcherSpec, PipelineCandidate, StabilitySink, validate_pipeline};

    fn cand(
        row_id: &str,
        from_value: &str,
        to_value: &str,
        surfaces: &[&str],
        matcher: MatcherSpec,
    ) -> PipelineCandidate {
        PipelineCandidate {
            row_id: row_id.to_owned(),
            from_value: from_value.to_owned(),
            to_value: to_value.to_owned(),
            rewrite_surfaces: surfaces.iter().map(|s| (*s).to_owned()).collect(),
            matcher,
            files: Vec::new(),
            provenance: vec![row_id.to_owned()],
            ambiguity_family: None,
        }
    }

    fn lit() -> MatcherSpec {
        MatcherSpec {
            algorithm: MatcherKind::Literal,
            identity_field: None,
            substring: false,
        }
    }

    fn cons(field: &str) -> MatcherSpec {
        MatcherSpec {
            algorithm: MatcherKind::Conservative,
            identity_field: Some(field.to_owned()),
            substring: false,
        }
    }

    fn sub(field: &str) -> MatcherSpec {
        MatcherSpec {
            algorithm: MatcherKind::Conservative,
            identity_field: Some(field.to_owned()),
            substring: true,
        }
    }

    #[test]
    fn normalize_merges_duplicates_drops_noops_and_rejects_unsafe_paths() {
        let noop = cand(
            "identity:same",
            "a",
            "a",
            &["content", "path"],
            cons("owner"),
        );
        let mut a = cand("identity:a", "foo", "bar", &["content"], cons("owner"));
        a.provenance = vec!["first".to_owned()];
        let mut b = cand("identity:b", "foo", "bar", &["content"], cons("owner"));
        b.provenance = vec!["second".to_owned()];
        let mut d1 = cand(
            "identity:d1",
            "Demo",
            "New Acme",
            &["content"],
            cons("owner"),
        );
        d1.ambiguity_family = Some("display_name".to_owned());
        let mut d2 = cand(
            "identity:d2",
            "Demo",
            "NewAcme",
            &["content"],
            cons("owner"),
        );
        d2.ambiguity_family = Some("display_name".to_owned());

        let out = validate_pipeline(&[noop, a, b, d1, d2], None, &BTreeSet::new(), &[], &[])
            .expect("normalized");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].provenance, vec!["first", "second"]);
        assert_eq!(out[1].to_value, "New Acme");
        assert_eq!(MatcherKind::Paranoid.as_str(), "paranoid");

        for (from, to) in [("a/b", "c"), ("a", "b/c"), ("a", ".."), ("a", "")] {
            let bad = cand("replace:1", from, to, &["path"], lit());
            assert!(validate_pipeline(&[bad], None, &BTreeSet::new(), &[], &[]).is_err());
        }

        // Missing identity_field on conservative matcher refused.
        let bad_matcher = cand(
            "identity:broken",
            "a",
            "b",
            &["content"],
            MatcherSpec {
                algorithm: MatcherKind::Conservative,
                identity_field: None,
                substring: false,
            },
        );
        assert!(validate_pipeline(&[bad_matcher], None, &BTreeSet::new(), &[], &[]).is_err());
    }

    #[test]
    fn ambiguity_content_symlink_and_stability_sinks_enforced() {
        // #45: declared replace rule and identity row with same FROM may coexist.
        let mut r_scoped = cand("replace:1", "demo", "custom", &["content"], lit());
        r_scoped.files = vec!["docs/a.md".to_owned()];
        let id_global = cand(
            "identity:app_name",
            "demo",
            "other",
            &["content"],
            cons("app_name"),
        );
        assert!(
            validate_pipeline(&[r_scoped, id_global], None, &BTreeSet::new(), &[], &[]).is_ok()
        );

        // Disjoint exact content scopes allowed; overlapping refused.
        let mut r1 = cand("replace:1", "demo", "one", &["content"], lit());
        r1.files = vec!["a.txt".to_owned()];
        let mut r2 = cand("replace:2", "demo", "two", &["content"], lit());
        r2.files = vec!["b.txt".to_owned()];
        assert!(
            validate_pipeline(&[r1.clone(), r2.clone()], None, &BTreeSet::new(), &[], &[]).is_ok()
        );
        r2.files = vec!["a.txt".to_owned()];
        assert!(validate_pipeline(&[r1, r2], None, &BTreeSet::new(), &[], &[]).is_err());

        // Self-emission, #44 incompatible nesting vs compatible nesting, ordered dep, stale-source.
        let self_emit = cand(
            "identity:a",
            "foo",
            "foo_bar",
            &["content"],
            sub("app_name"),
        );
        assert!(validate_pipeline(&[self_emit], None, &BTreeSet::new(), &[], &[]).is_err());

        let r_nest = cand("replace:1", "demo", "spud", &["content"], lit());
        let id_incompat = cand(
            "identity:pkg",
            "demo_widget",
            "potato_launcher",
            &["content"],
            cons("package_name"),
        );
        assert!(
            validate_pipeline(
                &[r_nest.clone(), id_incompat],
                None,
                &BTreeSet::new(),
                &[],
                &[]
            )
            .unwrap_err()
            .to_string()
            .contains("nested rendered source")
        );
        let id_compat = cand(
            "identity:pkg",
            "demo_widget",
            "spud_widget",
            &["content"],
            cons("package_name"),
        );
        assert!(validate_pipeline(&[r_nest, id_compat], None, &BTreeSet::new(), &[], &[]).is_ok());

        let p1 = cand("identity:a", "alpha", "beta", &["content"], cons("owner"));
        let p2 = cand("identity:b", "beta", "gamma", &["content"], cons("owner"));
        assert!(
            validate_pipeline(&[p1.clone(), p2.clone()], None, &BTreeSet::new(), &[], &[])
                .unwrap_err()
                .to_string()
                .contains("ordered content dependency")
        );
        assert!(
            validate_pipeline(&[p2, p1], None, &BTreeSet::new(), &[], &[])
                .unwrap_err()
                .to_string()
                .contains("stale-source emission")
        );

        // Symlink surface mirrors #44 nesting, ordered dependency, stale emission.
        let s1 = cand("replace:1", "demo", "spud", &["symlink"], lit());
        let s2 = cand(
            "identity:pkg",
            "demo_widget",
            "potato",
            &["symlink"],
            cons("package_name"),
        );
        assert!(
            validate_pipeline(&[s1, s2], None, &BTreeSet::new(), &[], &[])
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );
        let sl1 = cand("identity:a", "alpha", "beta", &["symlink"], cons("owner"));
        let sl2 = cand("identity:b", "beta", "gamma", &["symlink"], cons("owner"));
        assert!(
            validate_pipeline(
                &[sl1.clone(), sl2.clone()],
                None,
                &BTreeSet::new(),
                &[],
                &[]
            )
            .is_err()
        );
        assert!(validate_pipeline(&[sl2, sl1], None, &BTreeSet::new(), &[], &[]).is_err());

        // Stability sink refusal.
        let mover = cand("identity:a", "alpha", "beta", &["content"], cons("owner"));
        let sink = StabilitySink {
            sink_id: "destination:other".to_owned(),
            value: "alpha".to_owned(),
            provenance: vec!["dest".to_owned()],
        };
        assert!(
            validate_pipeline(&[mover], None, &BTreeSet::new(), &[sink], &[])
                .unwrap_err()
                .to_string()
                .contains("destination stability conflict")
        );
    }

    #[test]
    fn path_graph_cycles_and_target_path_simulation_with_keep_names() {
        // Path graph cycle & linear path dependency.
        let c1 = cand("identity:a", "alpha", "beta", &["path"], cons("owner"));
        let c2 = cand("identity:b", "beta", "alpha", &["path"], cons("owner"));
        assert!(
            validate_pipeline(&[c1.clone(), c2], None, &BTreeSet::new(), &[], &[])
                .unwrap_err()
                .to_string()
                .contains("path dependency cycle")
        );
        let c3 = cand("identity:b", "beta", "gamma", &["path"], cons("owner"));
        assert!(
            validate_pipeline(&[c1, c3], None, &BTreeSet::new(), &[], &[])
                .unwrap_err()
                .to_string()
                .contains("path dependency")
        );

        // Multi-pass nested path rename, root press/ protection, keep_names protection, stationary symlink.
        let id = cand(
            "identity:pkg",
            "demo",
            "acme",
            &["path"],
            cons("package_name"),
        );
        let paths = vec![
            "press/demo.txt".to_owned(),
            "demo/demo.rs".to_owned(),
            "demo-keep/file.rs".to_owned(),
            "acme".to_owned(),
        ];
        let syms = BTreeSet::from(["acme".to_owned()]);
        validate_pipeline(
            std::slice::from_ref(&id),
            Some(&paths),
            &syms,
            &[],
            &["demo-keep".to_owned()],
        )
        .expect("keep_names & stationary symlink succeed");

        // Converging target paths without stationary symlink refused.
        let collide = vec!["demo.txt".to_owned(), "acme.txt".to_owned()];
        assert!(
            validate_pipeline(
                std::slice::from_ref(&id),
                Some(&collide),
                &BTreeSet::new(),
                &[],
                &[]
            )
            .unwrap_err()
            .to_string()
            .contains("converging target paths")
        );

        // Moving into scope & moving out of scope refused.
        let mut r_outer = cand("replace:1", "old", "new", &["path"], lit());
        r_outer.files = vec!["old/**".to_owned()];
        let mut r_inner = cand("replace:2", "leaf", "renamed", &["path"], lit());
        r_inner.files = vec!["new/**".to_owned()];
        assert!(
            validate_pipeline(
                &[r_outer.clone(), r_inner],
                Some(&["old/leaf.rs".to_owned()]),
                &BTreeSet::new(),
                &[],
                &[],
            )
            .unwrap_err()
            .to_string()
            .contains("into the scope")
        );

        let mut r_deeper = cand("replace:2", "leaf", "renamed", &["path"], lit());
        r_deeper.files = vec!["old/**".to_owned()];
        assert!(
            validate_pipeline(
                &[r_outer, r_deeper],
                Some(&["old/leaf.rs".to_owned()]),
                &BTreeSet::new(),
                &[],
                &[],
            )
            .unwrap_err()
            .to_string()
            .contains("out of the scope")
        );

        // Shared prefix conflicting destinations refused.
        let mut p_a = cand("replace:1", "pkg", "one", &["path"], lit());
        p_a.files = vec!["pkg/a.rs".to_owned()];
        let mut p_b = cand("replace:2", "pkg", "two", &["path"], lit());
        p_b.files = vec!["pkg/b.rs".to_owned()];
        assert!(
            validate_pipeline(
                &[p_a, p_b],
                Some(&["pkg/a.rs".to_owned(), "pkg/b.rs".to_owned()]),
                &BTreeSet::new(),
                &[],
                &[],
            )
            .unwrap_err()
            .to_string()
            .contains("shared prefix")
        );

        // Keep-name broken across directory move refused.
        let keep_dir = cand("identity:owner", "acme", "zeta", &["path"], cons("owner"));
        assert!(
            validate_pipeline(
                &[keep_dir],
                Some(&["acme/other.rs".to_owned(), "acme/keep.rs".to_owned()]),
                &BTreeSet::new(),
                &[],
                &["acme/keep.rs".to_owned()],
            )
            .unwrap_err()
            .to_string()
            .contains("keep_names")
        );

        // Literal/substring replace_outside_kept, converging prefixes in one pass, empty provenance,
        // and disjoint exact path scopes with target paths known.
        let mut lit_keep = cand("replace:k", "demo", "zeta", &["path"], lit());
        lit_keep.provenance.clear();
        validate_pipeline(
            &[lit_keep],
            Some(&["demo-keep/demo.rs".to_owned()]),
            &BTreeSet::new(),
            &[],
            &["demo-keep".to_owned()],
        )
        .expect("literal keep_names path ok");

        let mut p1 = cand("replace:1", "alpha", "same", &["path"], lit());
        p1.files = vec!["alpha/a.rs".to_owned()];
        let mut p2 = cand("replace:2", "beta", "same", &["path"], lit());
        p2.files = vec!["beta/b.rs".to_owned()];
        assert!(
            validate_pipeline(
                &[p1, p2],
                Some(&["alpha/a.rs".to_owned(), "beta/b.rs".to_owned()]),
                &BTreeSet::new(),
                &[],
                &[],
            )
            .unwrap_err()
            .to_string()
            .contains("converging path prefixes")
        );

        // Disjoint exact path scopes for same source allowed when target_paths_known.
        let mut d1 = cand("replace:1", "same", "one", &["path"], lit());
        d1.files = vec!["a/same.rs".to_owned()];
        let mut d2 = cand("replace:2", "same", "two", &["path"], lit());
        d2.files = vec!["b/same.rs".to_owned()];
        validate_pipeline(
            &[d1, d2],
            Some(&["a/same.rs".to_owned(), "b/same.rs".to_owned()]),
            &BTreeSet::new(),
            &[],
            &[],
        )
        .expect("disjoint exact path scopes ok");

        // Stability sink with empty provenance.
        let mut mover = cand("identity:a", "alpha", "beta", &["content"], cons("owner"));
        mover.provenance.clear();
        let sink = StabilitySink {
            sink_id: "destination:x".to_owned(),
            value: "alpha".to_owned(),
            provenance: Vec::new(),
        };
        assert!(validate_pipeline(&[mover], None, &BTreeSet::new(), &[sink], &[]).is_err());

        // Non-terminating / cycling target-path simulation (cycle via scoped rules).
        let mut cyc1 = cand("replace:1", "aa", "bb", &["path"], lit());
        cyc1.files = vec!["aa/x.rs".to_owned()];
        let mut cyc2 = cand("replace:2", "bb", "aa", &["path"], lit());
        cyc2.files = vec!["bb/x.rs".to_owned()];
        assert!(
            validate_pipeline(
                &[cyc1, cyc2],
                Some(&["aa/x.rs".to_owned()]),
                &BTreeSet::new(),
                &[],
                &[],
            )
            .is_err()
        );
    }
}
