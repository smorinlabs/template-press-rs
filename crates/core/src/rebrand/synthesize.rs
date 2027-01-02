//! Deterministic, equality-preserving, containment-safe synthetic identity generator.
//!
//! Ported from `template_press.rebrand.synthesize` (Task 10, Decision 6, issue #46).
//! Builds the synthetic destination `Identity` that `press verify` presses the hermetic
//! sandbox toward using only SHA-256 (never wall-clock time or randomness).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};

use super::clean::py_repr;
use super::identity::{
    DISPLAY_FORM_NAMES, Identity, OPTIONAL_FIELDS, REQUIRED_FIELDS, ValidationError, cargo_ident,
    cargo_identity_problem, display_forms, validate_display_name, validate_field,
};

const JOIN_SEPARATORS: [&str; 5] = ["_", "-", ".", " ", ""];
const PREFIX_SEED: &str = "template-press:synthesize:prefix";
const PREFIX_HEX_LEN: usize = 9;
const TOKEN_LEN: usize = 24;
const EMAIL_LOCAL_HEX_LEN: usize = 6;
const EMAIL_DOMAIN_LEN: usize = 10;
const EMAIL_TLD_LEN: usize = 3;
const MAX_ATTEMPTS: usize = 1000;
const CARGO_SUFFIX_LETTERS: &str = "xyzwvutsrqponmlkjihgfedcba";

static SHAPE_SEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[-_]+").expect("valid shape separator regex"));

fn sha256_bytes(input: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(input: &str) -> String {
    hex_encode(&sha256_bytes(input))
}

fn capitalize_py(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::new();
    for c in first.to_uppercase() {
        out.push(c);
    }
    for c in chars {
        for lc in c.to_lowercase() {
            out.push(lc);
        }
    }
    out
}

fn words_of(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in value.chars() {
        if matches!(ch, '_' | '-' | '.' | ' ') {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if let Some(prev) = current.chars().last()
            && prev.is_lowercase()
            && ch.is_uppercase()
        {
            words.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
        .into_iter()
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

fn variants_of(value: &str) -> BTreeSet<String> {
    let words = words_of(value);
    let mut forms = BTreeSet::new();
    forms.insert(value.to_owned());
    forms.insert(value.to_lowercase());
    forms.insert(value.to_uppercase());
    if !words.is_empty() {
        let upper_words: Vec<String> = words.iter().map(|w| w.to_uppercase()).collect();
        let cap_words: Vec<String> = words.iter().map(|w| capitalize_py(w)).collect();
        for sep in JOIN_SEPARATORS {
            forms.insert(words.join(sep));
            forms.insert(upper_words.join(sep));
            forms.insert(cap_words.join(sep));
        }
        let mut camel = words[0].clone();
        for w in &cap_words[1..] {
            camel.push_str(w);
        }
        forms.insert(camel);
        forms.insert(cap_words.concat());
    }
    forms.remove("");
    forms
}

fn source_variants(values: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for value in values {
        out.extend(variants_of(value));
    }
    out
}

fn collides(candidate: &str, variants: &BTreeSet<String>) -> bool {
    let lowered = candidate.to_lowercase();
    for variant in variants {
        if variant.is_empty() {
            continue;
        }
        let v = variant.to_lowercase();
        if lowered.contains(&v) || v.contains(&lowered) {
            return true;
        }
    }
    false
}

fn leading_letter(digest: &[u8; 32]) -> char {
    char::from(b'a' + (digest[0] % 26))
}

fn word_letters(digest: &[u8; 32], start: usize, count: usize) -> String {
    (0..count)
        .map(|i| char::from(b'a' + (digest[start + i] % 26)))
        .collect()
}

fn safe_prefix(variants: &BTreeSet<String>) -> Result<String, ValidationError> {
    for counter in 0..MAX_ATTEMPTS {
        let digest = sha256_bytes(&format!("{PREFIX_SEED}\0{counter}"));
        let hex = hex_encode(&digest);
        let mut candidate = String::with_capacity(1 + PREFIX_HEX_LEN);
        candidate.push(leading_letter(&digest));
        candidate.push_str(&hex[..PREFIX_HEX_LEN]);
        if !collides(&candidate, variants) {
            return Ok(candidate);
        }
    }
    Err(ValidationError::new(format!(
        "synthesize: could not derive a containment-free prefix within {MAX_ATTEMPTS} attempts"
    )))
}

fn token_form(prefix: &str, digest: &str) -> String {
    let mut combined = String::with_capacity(prefix.len() + digest.len());
    combined.push_str(prefix);
    combined.push_str(digest);
    combined.truncate(TOKEN_LEN);
    combined
}

fn email_form(prefix: &str, digest: &str) -> String {
    let mut local = String::with_capacity(prefix.len() + EMAIL_LOCAL_HEX_LEN);
    local.push_str(prefix);
    local.push_str(&digest[..EMAIL_LOCAL_HEX_LEN]);
    let domain_start = EMAIL_LOCAL_HEX_LEN;
    let domain = &digest[domain_start..domain_start + EMAIL_DOMAIN_LEN];
    let tld_start = domain_start + EMAIL_DOMAIN_LEN;
    let tld = &digest[tld_start..tld_start + EMAIL_TLD_LEN];
    format!("{local}@{domain}.{tld}")
}

fn synth_value(
    value: &str,
    fields: &[&str],
    prefix: &str,
    used: &mut BTreeSet<String>,
    variants: &BTreeSet<String>,
    extra_check: Option<&dyn Fn(&str) -> bool>,
) -> Result<String, ValidationError> {
    let is_email = fields.contains(&"email");
    for counter in 0..MAX_ATTEMPTS {
        let digest = sha256_hex(&format!("{value}\0{counter}"));
        let candidate = if is_email {
            email_form(prefix, &digest)
        } else {
            token_form(prefix, &digest)
        };
        if used.contains(&candidate) || collides(&candidate, variants) {
            continue;
        }
        if let Some(check) = extra_check
            && !check(&candidate)
        {
            continue;
        }
        used.insert(candidate.clone());
        return Ok(candidate);
    }
    Err(ValidationError::new(format!(
        "synthesize: could not derive a distinct, containment-free value for field(s) {} \
         within {MAX_ATTEMPTS} attempts",
        fields.join(", ")
    )))
}

fn synth_display(
    value: &str,
    variants: &BTreeSet<String>,
    used: &mut BTreeSet<String>,
) -> Result<String, ValidationError> {
    for counter in 0..MAX_ATTEMPTS {
        let digest = sha256_bytes(&format!("display\0{value}\0{counter}"));
        let w1 = capitalize_py(&word_letters(&digest, 0, 6));
        let w2 = capitalize_py(&word_letters(&digest, 6, 6));
        let candidate = format!("{w1} {w2}");
        let glued = format!("{w1}{w2}");
        if !used.contains(&candidate)
            && !collides(&candidate, variants)
            && !collides(&glued, variants)
        {
            used.insert(candidate.clone());
            return Ok(candidate);
        }
    }
    Err(ValidationError::new(format!(
        "synthesize: could not derive a containment-free display name within {MAX_ATTEMPTS} attempts"
    )))
}

fn slot_values(identity: &Identity) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for &field in REQUIRED_FIELDS {
        if let Some(val) = identity.field_value(field) {
            out.push((field.to_owned(), val));
        }
    }
    out.push(("app_name_upper".to_owned(), identity.app_name_upper()));
    if let Some(ref display) = identity.display_name {
        let forms = display_forms(display);
        for &form in DISPLAY_FORM_NAMES {
            if let Some(val) = forms.get(form) {
                out.push((format!("display_{form}"), val.to_owned()));
            }
        }
    }
    if let Some(ref npm) = identity.npm_name {
        out.push(("npm_name".to_owned(), npm.clone()));
    }
    if let Some(ref cli) = identity.cli_name {
        out.push(("cli_name".to_owned(), cli.clone()));
    }
    out
}

fn signature_values(identity: &Identity) -> Vec<(String, String)> {
    let mut out = slot_values(identity);
    for (role, name) in &identity.cargo_names {
        out.push((format!("cargo_exact_{role}"), name.clone()));
        out.push((format!("cargo_ident_{role}"), cargo_ident(name)));
    }
    out
}

fn slot_classes(slots: &[(String, String)]) -> Vec<(String, Vec<String>)> {
    let mut order: Vec<(String, Vec<String>)> = Vec::new();
    for (slot, value) in slots {
        if let Some((_, members)) = order.iter_mut().find(|(v, _)| v == value) {
            members.push(slot.clone());
        } else {
            order.push((value.clone(), vec![slot.clone()]));
        }
    }
    order
}

fn is_entangled(slots: &[String]) -> bool {
    let has_derived = slots
        .iter()
        .any(|s| s == "app_name_upper" || s.starts_with("display_"));
    has_derived && slots.len() > 1
}

fn assert_equality_signature(source: &Identity, dest: &Identity) -> Result<(), ValidationError> {
    let src: BTreeMap<String, String> = signature_values(source).into_iter().collect();
    let dst: BTreeMap<String, String> = signature_values(dest).into_iter().collect();
    let keys: Vec<&String> = src.keys().collect();
    for i in 0..keys.len() {
        for j in (i + 1)..keys.len() {
            let left = keys[i];
            let right = keys[j];
            let src_eq = src.get(left) == src.get(right);
            let dst_eq = dst.get(left) == dst.get(right);
            if src_eq != dst_eq {
                return Err(ValidationError::new(format!(
                    "synthesize: equality signature broken for ({left}, {right}): source {}, dest {}",
                    if src_eq { "equal" } else { "distinct" },
                    if dst_eq { "equal" } else { "distinct" }
                )));
            }
        }
    }
    Ok(())
}

fn synthesize_plain(
    values: &BTreeMap<String, String>,
    display: Option<&str>,
    prefix: &str,
    variants: &BTreeSet<String>,
) -> Result<Identity, ValidationError> {
    // Preserve REQUIRED_FIELDS insertion order for equality classes (matches Python dict order).
    let mut classes: Vec<(String, Vec<&str>)> = Vec::new();
    for &field in REQUIRED_FIELDS {
        let val = values
            .get(field)
            .ok_or_else(|| ValidationError::new(format!("missing required field {field}")))?;
        if let Some((_, fields)) = classes.iter_mut().find(|(v, _)| v == val) {
            fields.push(field);
        } else {
            classes.push((val.clone(), vec![field]));
        }
    }

    let mut dest_by_value: BTreeMap<String, String> = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (value, fields) in &classes {
        let minted = synth_value(value, fields, prefix, &mut used, variants, None)?;
        dest_by_value.insert(value.clone(), minted);
    }

    let req_map: BTreeMap<String, String> = REQUIRED_FIELDS
        .iter()
        .map(|&f| {
            let src_val = &values[f];
            (f.to_owned(), dest_by_value[src_val].clone())
        })
        .collect();
    let mut dest = Identity::from_mapping(&req_map, None)?;
    if let Some(disp) = display {
        dest.display_name = Some(synth_display(disp, variants, &mut used)?);
    }
    Ok(dest)
}

fn source_signature(display: &str) -> (bool, bool, bool) {
    let forms = display_forms(display);
    (
        forms.spaced == forms.pascal,
        forms.spaced == forms.camel,
        forms.pascal == forms.camel,
    )
}

fn maskable_alphabet(ch: char) -> Option<&'static [char]> {
    static DIGITS: [char; 10] = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];
    static LOWER: [char; 26] = [
        'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', 'p', 'q', 'r',
        's', 't', 'u', 'v', 'w', 'x', 'y', 'z',
    ];
    static UPPER: [char; 26] = [
        'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R',
        'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z',
    ];
    if ch.is_numeric() && ch.is_ascii_digit() {
        return Some(&DIGITS);
    }
    if ch.is_alphabetic() {
        if ch.is_lowercase() {
            let up: String = ch.to_uppercase().collect();
            if up.chars().count() == 1 && up.to_lowercase() == ch.to_string() {
                return Some(&LOWER);
            }
        }
        if ch.is_uppercase() {
            let lo: String = ch.to_lowercase().collect();
            if lo.chars().count() == 1 && lo.to_uppercase() == ch.to_string() {
                return Some(&UPPER);
            }
        }
    }
    None
}

fn masked_candidates(display: &str) -> Vec<String> {
    let chars_orig: Vec<char> = display.chars().collect();
    let positions: Vec<(usize, &'static [char])> = chars_orig
        .iter()
        .enumerate()
        .filter_map(|(i, &ch)| maskable_alphabet(ch).map(|alpha| (i, alpha)))
        .collect();
    if positions.is_empty() {
        return Vec::new();
    }
    let mut family_size: usize = 1;
    for &(_, alpha) in &positions {
        family_size = family_size.saturating_mul(alpha.len());
    }
    let count = family_size.min(MAX_ATTEMPTS);
    let offsets: Vec<usize> = positions
        .iter()
        .map(|&(index, _)| {
            usize::from(
                sha256_bytes(&format!(
                    "template-press:synthesize:mask\0{display}\0{index}"
                ))[0],
            )
        })
        .collect();

    let mut out = Vec::with_capacity(count);
    let mut chars = chars_orig;
    for counter in 0..count {
        let mut remainder = counter;
        for (&(pos, alpha), &offset) in positions.iter().zip(&offsets) {
            let size = alpha.len();
            let digit = remainder % size;
            remainder /= size;
            chars[pos] = alpha[(digit + offset) % size];
        }
        out.push(chars.iter().collect());
    }
    out
}

fn fallback_candidate(
    display: &str,
    sp_pa: bool,
    sp_ca: bool,
    pa_ca: bool,
    counter: usize,
) -> String {
    let single_word = sp_pa || sp_ca;
    let length = 4 + counter / 64;
    let digest = sha256_bytes(&format!(
        "template-press:synthesize:mask-fallback\0{display}\0{counter}"
    ));
    let letters: String = (0..length)
        .map(|i| char::from(b'a' + (digest[i % digest.len()] % 26)))
        .collect();
    if single_word {
        let leading = if sp_pa && pa_ca {
            (digest[0] % 10).to_string()
        } else if sp_pa {
            letters[..1].to_uppercase()
        } else {
            letters[..1].to_owned()
        };
        format!("{leading}{}", &letters[1..])
    } else {
        let split = (length / 2).max(2);
        let first = if pa_ca {
            format!("{}{}", digest[0] % 10, &letters[1..split])
        } else {
            capitalize_py(&letters[..split])
        };
        let rest = capitalize_py(&letters[split..]);
        let second = if rest.is_empty() {
            capitalize_py(&letters[..1])
        } else {
            rest
        };
        format!("{first} {second}")
    }
}

fn entangled_display_classes(
    display: &str,
    classes: &BTreeMap<String, Vec<String>>,
) -> Vec<(String, String)> {
    let src_forms = display_forms(display);
    let mut out = Vec::new();
    for &form in DISPLAY_FORM_NAMES {
        let val = src_forms.get(form).unwrap_or("");
        let is_ent = classes.get(val).is_some_and(|slots| is_entangled(slots));
        if is_ent {
            out.push((form.to_owned(), val.to_owned()));
        }
    }
    out
}

fn check_display_candidate(
    candidate: &str,
    entangled_forms: &[(String, String)],
    classes: &BTreeMap<String, Vec<String>>,
    class_of: &BTreeMap<String, String>,
    used: &BTreeSet<String>,
    variants: &BTreeSet<String>,
) -> Option<BTreeMap<String, String>> {
    let cand_forms = display_forms(candidate);

    for i in 0..entangled_forms.len() {
        for j in (i + 1)..entangled_forms.len() {
            let (ref form_a, ref cls_a) = entangled_forms[i];
            let (ref form_b, ref cls_b) = entangled_forms[j];
            if (cls_a == cls_b) != (cand_forms.get(form_a) == cand_forms.get(form_b)) {
                return None;
            }
        }
    }

    let mut proposal: BTreeMap<String, String> = BTreeMap::new();
    for (form, class_value) in entangled_forms {
        let value = cand_forms.get(form).unwrap_or("");
        match proposal.get(class_value) {
            Some(existing) if existing != value => return None,
            Some(_) => {}
            None => {
                proposal.insert(class_value.clone(), value.to_owned());
            }
        }
    }

    let app_value = &class_of["app_name"];
    let upper_value = &class_of["app_name_upper"];
    if let Some(upper_dest) = proposal.get(upper_value).cloned() {
        let app_dest = upper_dest.to_lowercase();
        if app_dest.to_uppercase() != upper_dest {
            return None;
        }
        match proposal.get(app_value) {
            Some(existing) if existing != &app_dest => return None,
            Some(_) => {}
            None => {
                proposal.insert(app_value.clone(), app_dest);
            }
        }
    }

    for (class_value, dest_value) in &proposal {
        if let Some(slots) = classes.get(class_value) {
            for slot in slots {
                if validate_field(slot, dest_value).is_err() {
                    return None;
                }
            }
        }
    }
    if validate_display_name(candidate).is_err() {
        return None;
    }

    let mut distinct_required: Vec<String> = proposal.values().cloned().collect();
    if let Some(app_dest) = proposal.get(app_value)
        && !proposal.contains_key(upper_value)
    {
        distinct_required.push(app_dest.to_uppercase());
    }
    let distinct_set: BTreeSet<&str> = distinct_required.iter().map(String::as_str).collect();
    if distinct_set.len() != distinct_required.len() {
        return None;
    }

    let mut all_values: BTreeSet<&str> = [
        cand_forms.spaced.as_str(),
        cand_forms.pascal.as_str(),
        cand_forms.camel.as_str(),
    ]
    .into_iter()
    .collect();
    all_values.extend(distinct_required.iter().map(String::as_str));
    for value in all_values {
        if used.contains(value) || collides(value, variants) {
            return None;
        }
    }
    Some(proposal)
}

fn synth_display_matched(
    display: &str,
    classes: &BTreeMap<String, Vec<String>>,
    class_of: &BTreeMap<String, String>,
    used: &BTreeSet<String>,
    variants: &BTreeSet<String>,
) -> Result<(String, BTreeMap<String, String>), ValidationError> {
    let entangled_forms = entangled_display_classes(display, classes);
    for candidate in masked_candidates(display) {
        if let Some(proposal) = check_display_candidate(
            &candidate,
            &entangled_forms,
            classes,
            class_of,
            used,
            variants,
        ) {
            return Ok((candidate, proposal));
        }
    }
    let (sp_pa, sp_ca, pa_ca) = source_signature(display);
    for counter in 0..MAX_ATTEMPTS {
        let candidate = fallback_candidate(display, sp_pa, sp_ca, pa_ca, counter);
        if let Some(proposal) = check_display_candidate(
            &candidate,
            &entangled_forms,
            classes,
            class_of,
            used,
            variants,
        ) {
            return Ok((candidate, proposal));
        }
    }
    Err(ValidationError::new(format!(
        "synthesize: could not derive a signature-matching destination display name for {} \
         within the attempt budget",
        py_repr(display)
    )))
}

fn synthesize_entangled(
    values: &BTreeMap<String, String>,
    display: Option<&str>,
    ordered_classes: &[(String, Vec<String>)],
    prefix: &str,
    variants: &BTreeSet<String>,
) -> Result<Identity, ValidationError> {
    let classes: BTreeMap<String, Vec<String>> = ordered_classes.iter().cloned().collect();
    let mut class_of: BTreeMap<String, String> = BTreeMap::new();
    for (value, slots) in ordered_classes {
        for slot in slots {
            class_of.insert(slot.clone(), value.clone());
        }
    }
    let mut dest_class_value: BTreeMap<String, String> = BTreeMap::new();
    let mut used = BTreeSet::new();
    let upper_value = class_of["app_name_upper"].clone();
    let app_value = class_of["app_name"].clone();

    let ensure_upper_derived = |dest_map: &mut BTreeMap<String, String>,
                                used_set: &mut BTreeSet<String>| {
        if let Some(app_dest) = dest_map.get(&app_value).cloned()
            && !dest_map.contains_key(&upper_value)
        {
            let derived_upper = app_dest.to_uppercase();
            dest_map.insert(upper_value.clone(), derived_upper.clone());
            used_set.insert(derived_upper);
        }
    };

    let mut dest_display: Option<String> = None;
    if let Some(disp) = display {
        let (cand, proposal) = synth_display_matched(disp, &classes, &class_of, &used, variants)?;
        for (k, v) in proposal {
            used.insert(v.clone());
            dest_class_value.insert(k, v);
        }
        let cand_forms = display_forms(&cand);
        used.insert(cand_forms.spaced);
        used.insert(cand_forms.pascal);
        used.insert(cand_forms.camel);
        dest_display = Some(cand);
        ensure_upper_derived(&mut dest_class_value, &mut used);
    }

    for &field in REQUIRED_FIELDS {
        let value = &values[field];
        if dest_class_value.contains_key(value) {
            continue;
        }
        let fields: Vec<&str> = REQUIRED_FIELDS
            .iter()
            .copied()
            .filter(|&f| values[f] == *value)
            .collect();
        let minted = if *value == app_value && is_entangled(&classes[&upper_value]) {
            let upper_slots = &classes[&upper_value];
            let used_snapshot = used.clone();
            let check = |candidate: &str| {
                let upper = candidate.to_uppercase();
                if used_snapshot.contains(&upper) || collides(&upper, variants) {
                    return false;
                }
                upper_slots
                    .iter()
                    .all(|slot| validate_field(slot, &upper).is_ok())
            };
            synth_value(value, &fields, prefix, &mut used, variants, Some(&check))?
        } else {
            synth_value(value, &fields, prefix, &mut used, variants, None)?
        };
        dest_class_value.insert(value.clone(), minted);
        ensure_upper_derived(&mut dest_class_value, &mut used);
    }

    let app_dest = &dest_class_value[&app_value];
    if dest_class_value.get(&upper_value).map(String::as_str)
        != Some(app_dest.to_uppercase().as_str())
    {
        return Err(ValidationError::new(
            "synthesize: internal inconsistency between app_name_upper's resolved class value \
             and app_name's derived uppercase form",
        ));
    }

    let req_map: BTreeMap<String, String> = REQUIRED_FIELDS
        .iter()
        .map(|&f| (f.to_owned(), dest_class_value[&values[f]].clone()))
        .collect();
    let mut dest = Identity::from_mapping(&req_map, None)?;
    dest.display_name = dest_display;
    Ok(dest)
}

fn with_exact_names(
    source: &Identity,
    mut dest: Identity,
    prefix: &str,
    variants: &BTreeSet<String>,
) -> Result<Identity, ValidationError> {
    let mut stripped_source = source.clone();
    stripped_source.npm_name = None;
    stripped_source.cli_name = None;
    let solved_source: BTreeMap<String, String> =
        slot_values(&stripped_source).into_iter().collect();
    let solved_dest: BTreeMap<String, String> = slot_values(&dest).into_iter().collect();
    let mut by_value: BTreeMap<String, String> = BTreeMap::new();
    for (slot, src_val) in &solved_source {
        if let Some(dst_val) = solved_dest.get(slot) {
            by_value.insert(src_val.clone(), dst_val.clone());
        }
    }
    let mut used: BTreeSet<String> = by_value.values().cloned().collect();
    for field in ["npm_name", "cli_name"] {
        let Some(value) = source.field_value(field) else {
            continue;
        };
        let mapped = if let Some(existing) = by_value.get(&value) {
            existing.clone()
        } else {
            let mut minted = synth_value(&value, &[field], prefix, &mut used, variants, None)?;
            if value.starts_with('@') {
                let scope = synth_value(
                    &format!("{value}\0scope"),
                    &[field],
                    prefix,
                    &mut used,
                    variants,
                    None,
                )?;
                minted = format!("@{scope}/{minted}");
            }
            by_value.insert(value, minted.clone());
            used.insert(minted.clone());
            minted
        };
        if field == "npm_name" {
            dest.npm_name = Some(mapped);
        } else {
            dest.cli_name = Some(mapped);
        }
    }
    Ok(dest)
}

fn shaped_like(token: &str, name: &str) -> String {
    // Equivalent to Python `re.split(r"([-_]+)", name)`.
    let mut words: Vec<&str> = Vec::new();
    let mut separators: Vec<&str> = Vec::new();
    let mut last = 0usize;
    for m in SHAPE_SEP_RE.find_iter(name) {
        let word = &name[last..m.start()];
        if !word.is_empty() {
            words.push(word);
        }
        separators.push(m.as_str());
        last = m.end();
    }
    let tail = &name[last..];
    if !tail.is_empty() {
        words.push(tail);
    }
    if words.is_empty() {
        return token.to_owned();
    }
    let mut text = token.to_owned();
    while text.len() < words.len() {
        text.push_str(&sha256_hex(&text));
    }
    let size = text.len() / words.len();
    let mut cuts: Vec<&str> = (0..(words.len() - 1))
        .map(|i| &text[i * size..(i + 1) * size])
        .collect();
    cuts.push(&text[(words.len() - 1) * size..]);
    let mut shaped = cuts[0].to_owned();
    for (idx, sep) in separators.iter().enumerate() {
        shaped.push_str(sep);
        if let Some(piece) = cuts.get(idx + 1) {
            shaped.push_str(piece);
        }
    }
    shaped
}

fn mint_cargo_name(
    stem: &str,
    separator: &str,
    taken: &mut BTreeSet<String>,
    variants: &BTreeSet<String>,
) -> Result<String, ValidationError> {
    for letter in CARGO_SUFFIX_LETTERS.chars() {
        for number in 1..100u32 {
            let name = format!("{stem}{separator}{letter}{number}");
            let ident = cargo_ident(&name);
            if !taken.contains(&ident) && !collides(&name, variants) && !collides(&ident, variants)
            {
                taken.insert(ident);
                return Ok(name);
            }
        }
    }
    Err(ValidationError::new(format!(
        "synthesize: could not derive a containment-free Cargo name from {}",
        py_repr(stem)
    )))
}

fn with_hyphens(name: &str, ident: &str) -> String {
    if name.chars().count() != ident.chars().count() {
        return ident.to_owned();
    }
    name.chars()
        .zip(ident.chars())
        .map(|(theirs, ours)| if theirs == '-' { '-' } else { ours })
        .collect()
}

fn display_tied_name(name: &str, source: &Identity, dest: &Identity) -> Option<String> {
    let (Some(src_disp), Some(dst_disp)) = (&source.display_name, &dest.display_name) else {
        return None;
    };
    let src_forms = display_forms(src_disp);
    let dst_forms = display_forms(dst_disp);
    for &form in DISPLAY_FORM_NAMES {
        let sf = src_forms.get(form).unwrap_or("");
        let df = dst_forms.get(form).unwrap_or("");
        if sf == name {
            return Some(df.to_owned());
        }
        if sf == cargo_ident(name) {
            return Some(with_hyphens(name, df));
        }
    }
    None
}

fn cargo_destinations(
    source: &Identity,
    dest: &Identity,
    variants: &BTreeSet<String>,
) -> Result<BTreeMap<String, String>, ValidationError> {
    let primary = source
        .cargo_names
        .iter()
        .find(|(_, name)| cargo_ident(name) == source.package_name);
    let base = match primary {
        Some((_, pname)) => display_tied_name(pname, source, dest)
            .unwrap_or_else(|| shaped_like(&dest.package_name, pname)),
        None => dest.package_name.clone(),
    };
    let ident = cargo_ident(&base);
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    if let Some((role, _)) = primary {
        names.insert(role.clone(), base);
    }
    for (role, name) in &source.cargo_names {
        if !names.contains_key(role)
            && let Some(tied) = display_tied_name(name, source, dest)
        {
            names.insert(role.clone(), tied);
        }
    }
    let mut taken: BTreeSet<String> = names.values().map(|n| cargo_ident(n)).collect();
    taken.insert(ident.clone());
    let src_upper = source.app_name_upper();
    let upper_tied = src_upper == source.owner || src_upper == source.repo_name;
    let mut deferred: Vec<(&str, &str)> = Vec::new();
    for (role, name) in &source.cargo_names {
        if names.contains_key(role) {
            continue;
        }
        if cargo_ident(name) == src_upper {
            deferred.push((role.as_str(), name.as_str()));
        } else if name.contains('-') {
            names.insert(
                role.clone(),
                mint_cargo_name(&ident.replace('_', "-"), "-", &mut taken, variants)?,
            );
        } else if !name.contains('_')
            && (name == &source.owner
                || name == &source.repo_name
                || (name == &source.app_name && upper_tied))
        {
            names.insert(
                role.clone(),
                mint_cargo_name(&ident.replace('_', ""), "", &mut taken, variants)?,
            );
        } else {
            names.insert(
                role.clone(),
                mint_cargo_name(&ident, "_", &mut taken, variants)?,
            );
        }
    }
    let app_dest = source
        .cargo_names
        .iter()
        .find_map(|(role, name)| {
            names
                .get(role)
                .filter(|_| cargo_ident(name) == source.app_name)
                .map(|n| cargo_ident(n))
        })
        .unwrap_or_else(|| dest.app_name.clone());
    for (role, name) in deferred {
        names.insert(
            role.to_owned(),
            with_hyphens(name, &app_dest.to_uppercase()),
        );
    }
    Ok(names)
}

fn with_cargo_names(
    source: &Identity,
    mut dest: Identity,
    variants: &BTreeSet<String>,
) -> Result<Identity, ValidationError> {
    if source.cargo_names.is_empty() {
        return Ok(dest);
    }
    let names = cargo_destinations(source, &dest, variants)?;
    let mut moved: BTreeMap<String, String> = BTreeMap::new();
    for (role, name) in &source.cargo_names {
        let new_name = &names[role];
        moved.insert(name.clone(), new_name.clone());
        moved.insert(cargo_ident(name), cargo_ident(new_name));
    }
    if let Some(app_moved) = moved.get(&source.app_name).cloned() {
        moved.insert(source.app_name_upper(), app_moved.to_uppercase());
    }
    for &field in REQUIRED_FIELDS.iter().chain(OPTIONAL_FIELDS.iter()) {
        if let Some(val) = source.field_value(field)
            && let Some(new_val) = moved.get(&val)
        {
            match field {
                "package_name" => dest.package_name.clone_from(new_val),
                "repo_name" => dest.repo_name.clone_from(new_val),
                "app_name" => dest.app_name.clone_from(new_val),
                "author" => dest.author.clone_from(new_val),
                "email" => dest.email.clone_from(new_val),
                "owner" => dest.owner.clone_from(new_val),
                "display_name" => dest.display_name = Some(new_val.clone()),
                "npm_name" => dest.npm_name = Some(new_val.clone()),
                "cli_name" => dest.cli_name = Some(new_val.clone()),
                _ => {}
            }
        }
    }
    dest.cargo_names = names.clone();
    let source_slots: BTreeMap<String, String> = slot_values(source).into_iter().collect();
    let unrelated: BTreeSet<String> = slot_values(&dest)
        .into_iter()
        .filter_map(|(slot, value)| {
            let src_val = source_slots.get(&slot)?;
            (!moved.contains_key(src_val)).then_some(value)
        })
        .collect();
    for name in names.values() {
        let ident = cargo_ident(name);
        if unrelated.contains(name)
            || unrelated.contains(&ident)
            || collides(name, variants)
            || collides(&ident, variants)
        {
            return Err(ValidationError::new(format!(
                "synthesize: Cargo destination {} collides with another synthetic or source \
                 identity value",
                py_repr(name)
            )));
        }
    }
    Ok(dest)
}

/// Build the deterministic, equality-preserving, containment-free synthetic destination
/// identity for `source`.
pub fn synthesize_dest(source: &Identity) -> Result<Identity, ValidationError> {
    let mut values: BTreeMap<String, String> = source
        .as_prompted_fields()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    let display = values.remove("display_name");

    let mut variant_inputs: Vec<String> = values.values().cloned().collect();
    if let Some(ref d) = display {
        variant_inputs.push(d.clone());
    }
    variant_inputs.extend(source.cargo_names.values().cloned());
    let variants = source_variants(&variant_inputs);
    let prefix = safe_prefix(&variants)?;

    let slots = slot_values(source);
    let classes = slot_classes(&slots);
    let dest = if classes.iter().any(|(_, members)| is_entangled(members)) {
        synthesize_entangled(&values, display.as_deref(), &classes, &prefix, &variants)?
    } else {
        synthesize_plain(&values, display.as_deref(), &prefix, &variants)?
    };
    let dest = with_exact_names(source, dest, &prefix, &variants)?;
    let dest = with_cargo_names(source, dest, &variants)?;

    dest.validate()?;
    if cargo_identity_problem(source, source, &BTreeSet::new()).is_none() {
        assert_equality_signature(source, &dest)?;
    }
    Ok(dest)
}

/// Made-up identities whose names relate to each other in other ways than those of `source`.
///
/// [`synthesize_dest`] keeps the relations of `source`, so it cannot show that a template breaks when
/// two names become equal or unrelated. The list is empty if `source` declares `cargo_names`, because
/// each crate name then follows its own rules.
pub fn synthesize_shapes(
    source: &Identity,
) -> Result<Vec<(&'static str, Identity)>, ValidationError> {
    if !source.cargo_names.is_empty() {
        return Ok(Vec::new());
    }
    let base = synthesize_dest(source)?;
    let mut inputs: Vec<String> = source
        .as_prompted_fields()
        .into_iter()
        .map(|(_, value)| value)
        .collect();
    inputs.extend(base.as_ordered_fields().into_iter().map(|(_, value)| value));
    let variants = source_variants(&inputs);
    let mut words = Vec::new();
    for counter in 0..MAX_ATTEMPTS {
        let word = word_letters(&sha256_bytes(&format!("shape\0{counter}")), 0, 9);
        if !collides(&word, &variants) && !words.contains(&word) {
            words.push(word);
        }
    }
    let [a, b, c, d, e, f, g, h, ..] = words.as_slice() else {
        return Err(ValidationError::new(
            "synthesize: could not find enough unused words",
        ));
    };
    let with_names = |package: String, repo: String, app: &str, cli: &str, npm: &str| {
        let mut shape = base.clone();
        shape.package_name = package;
        shape.repo_name = repo;
        app.clone_into(&mut shape.app_name);
        shape.cli_name = source.cli_name.as_ref().map(|_| cli.to_owned());
        shape.npm_name = source.npm_name.as_ref().map(|name| {
            if name.starts_with('@') {
                format!("@{h}/{npm}")
            } else {
                npm.to_owned()
            }
        });
        shape
    };
    let mut one_word = with_names(a.clone(), a.clone(), a, a, a);
    one_word.display_name = source.display_name.as_ref().map(|_| capitalize_py(a));
    let mut unrelated = with_names(format!("{a}_{b}"), format!("{c}-{d}"), e, f, g);
    unrelated.display_name = source
        .display_name
        .as_ref()
        .map(|_| format!("{} {}", capitalize_py(g), capitalize_py(h)));
    let shapes = vec![("one word", one_word), ("unrelated", unrelated)];
    for (_, shape) in &shapes {
        shape.validate()?;
    }
    Ok(shapes)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        collides, fallback_candidate, shaped_like, source_variants, synthesize_dest, words_of,
    };
    use crate::rebrand::identity::{Identity, display_forms};

    fn sample_source() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "dw".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: Some("Demo Widget".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn synthesize_plain_is_deterministic_valid_and_containment_free() {
        let src = sample_source();
        let d1 = synthesize_dest(&src).expect("synth 1");
        let d2 = synthesize_dest(&src).expect("synth 2");
        assert_eq!(d1, d2);
        // Byte-identical golden parity with Python `template-press==5.0.0` `synthesize_dest`.
        assert_eq!(d1.package_name, "f057575b38f6ca8d98b19f67");
        assert_eq!(d1.repo_name, "f057575b38f0e82de8575a1e");
        assert_eq!(d1.app_name, "f057575b3865501a0fa5c041");
        assert_eq!(d1.author, "f057575b38e6e263dd85619c");
        assert_eq!(d1.email, "f057575b38af7759@ef21b50f44.900");
        assert_eq!(d1.owner, "f057575b38a3aee4bd6946f6");
        assert_eq!(d1.display_name.as_deref(), Some("Axnrxh Kidypb"));
        d1.validate().expect("valid");
        let variants = source_variants(&[
            src.package_name.clone(),
            src.repo_name.clone(),
            src.app_name.clone(),
            src.author.clone(),
            src.email.clone(),
            src.owner.clone(),
            src.display_name.expect("disp"),
        ]);
        for (_, val) in d1.as_ordered_fields() {
            assert!(!collides(&val, &variants), "collision for {val}");
        }
    }

    #[test]
    fn synthesize_preserves_required_equalities_single_char_and_exact_and_cargo_names() {
        // Shared required fields + single-character owner + scoped npm_name + cargo_names.
        let src = Identity {
            package_name: "tool".to_owned(),
            repo_name: "tool".to_owned(),
            app_name: "tool".to_owned(),
            author: "z@example.com".to_owned(),
            email: "z@example.com".to_owned(),
            owner: "z".to_owned(),
            display_name: Some("Tool App".to_owned()),
            npm_name: Some("@scope/tool".to_owned()),
            cli_name: Some("tool".to_owned()),
            cargo_names: BTreeMap::from([
                ("core".to_owned(), "tool-core".to_owned()),
                ("root".to_owned(), "tool".to_owned()),
                ("cli".to_owned(), "tool_cli".to_owned()),
            ]),
        };
        let dst = synthesize_dest(&src).expect("synth complex");
        assert_eq!(dst.package_name, dst.repo_name);
        assert_eq!(dst.package_name, dst.app_name);
        assert_eq!(dst.author, dst.email);
        assert_eq!(dst.cli_name.as_deref(), Some(dst.package_name.as_str()));
        assert!(dst.npm_name.as_deref().is_some_and(|n| n.starts_with('@')));
        assert_eq!(dst.cargo_names.len(), 3);
        assert!(dst.cargo_names["core"].contains('-'));
    }

    #[test]
    fn synthesize_entangled_display_and_app_upper_preserves_signature() {
        // Entangled display_name == app_name (single-word lowercase) AND owner == app_name_upper!
        let src = Identity {
            package_name: "press".to_owned(),
            repo_name: "press".to_owned(),
            app_name: "press".to_owned(),
            author: "PRESS".to_owned(),
            email: "press@example.com".to_owned(),
            owner: "PRESS".to_owned(),
            display_name: Some("press".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        };
        let dst = synthesize_dest(&src).expect("entangled");
        // Byte-identical golden parity with Python `template-press==5.0.0` #46 entangled solver.
        assert_eq!(dst.package_name, "cuutu");
        assert_eq!(dst.owner, "CUUTU");
        assert_eq!(dst.email, "f057575b38375a3a@d25690c5ee.872");
        assert_eq!(dst.display_name.as_deref(), Some(dst.app_name.as_str()));
        assert_eq!(dst.owner, dst.app_name_upper());
        assert_eq!(dst.author, dst.owner);

        // Byte-identical golden parity for a 3-crate Cargo workspace identity.
        let cargo_src = Identity {
            package_name: "sample_crate_rs".to_owned(),
            repo_name: "sample-crate-rs".to_owned(),
            app_name: "scrate".to_owned(),
            author: "Sample Author".to_owned(),
            email: "sample@example.com".to_owned(),
            owner: "samplelabs".to_owned(),
            display_name: Some("Sample Crate Rs".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::from([
                ("cli".to_owned(), "sample-crate-rs-cli".to_owned()),
                ("core".to_owned(), "sample-crate-rs-core".to_owned()),
                ("lib".to_owned(), "sample-crate-rs".to_owned()),
            ]),
        };
        let cargo_dst = synthesize_dest(&cargo_src).expect("cargo golden");
        assert_eq!(cargo_dst.package_name, "f057575b_38d9cdab_ce697586");
        assert_eq!(cargo_dst.repo_name, "f057575b-38d9cdab-ce697586");
        assert_eq!(cargo_dst.app_name, "f057575b380f7674b0fa514a");
        assert_eq!(cargo_dst.display_name.as_deref(), Some("Ouhqyv Hglcsf"));
        assert_eq!(
            cargo_dst.cargo_names["cli"],
            "f057575b-38d9cdab-ce697586-x1"
        );
        assert_eq!(
            cargo_dst.cargo_names["core"],
            "f057575b-38d9cdab-ce697586-x2"
        );
        assert_eq!(cargo_dst.cargo_names["lib"], "f057575b-38d9cdab-ce697586");

        // Entangled uncased/punctuation display triggers fallback_candidates cleanly.
        let src_fb = Identity {
            package_name: "pkg".to_owned(),
            repo_name: "pkg".to_owned(),
            app_name: "app".to_owned(),
            author: "!!!".to_owned(),
            email: "a@b.co".to_owned(),
            owner: "own".to_owned(),
            display_name: Some("!!!".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        };
        let dst_fb = synthesize_dest(&src_fb).expect("fallback");
        assert_eq!(dst_fb.display_name.as_deref(), Some(dst_fb.author.as_str()));
        let forms = display_forms(dst_fb.display_name.as_deref().expect("d"));
        assert_eq!(forms.spaced, forms.pascal);
        assert_eq!(forms.pascal, forms.camel);

        // Direct checks of helper branches.
        assert_eq!(
            words_of("demoWidget_foo-bar.baz"),
            vec!["demo", "widget", "foo", "bar", "baz"]
        );
        assert!(shaped_like("abcdef1234", "a-b_c").contains('-'));
        assert!(fallback_candidate("Foo Bar", false, false, false, 0).contains(' '));
        assert!(fallback_candidate("1foo Bar", false, false, true, 0).contains(' '));
        assert!(!fallback_candidate("Foo", true, false, false, 0).contains(' '));
        assert!(!fallback_candidate("foo", false, true, false, 0).contains(' '));
    }

    #[test]
    fn synthesize_cargo_names_tied_to_display_owner_and_app_upper() {
        let src = Identity {
            package_name: "acme_root".to_owned(),
            repo_name: "acme-root".to_owned(),
            app_name: "ac".to_owned(),
            author: "Acme Dev".to_owned(),
            email: "dev@acme.test".to_owned(),
            owner: "AC".to_owned(),
            display_name: Some("Acme Brand".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::from([
                ("root".to_owned(), "acme-root".to_owned()),
                ("brand".to_owned(), "AcmeBrand".to_owned()),
                ("upper".to_owned(), "AC".to_owned()),
                ("glued".to_owned(), "ac".to_owned()),
            ]),
        };
        let dst = synthesize_dest(&src).expect("cargo tied");
        dst.validate().expect("valid");
        let dforms = display_forms(dst.display_name.as_deref().expect("d"));
        assert_eq!(dst.cargo_names["brand"], dforms.pascal);
        assert_eq!(dst.cargo_names["upper"], dst.app_name_upper());
    }

    #[test]
    fn synthesize_covers_entangled_without_display_exact_names_and_helper_edges() {
        // Entangled owner == app_name_upper WITHOUT display_name (hits check closure in synthesize_entangled).
        let no_disp = Identity {
            package_name: "demo_pkg".to_owned(),
            repo_name: "demo-pkg".to_owned(),
            app_name: "tool".to_owned(),
            author: "Demo Dev".to_owned(),
            email: "dev@example.com".to_owned(),
            owner: "TOOL".to_owned(),
            display_name: None,
            npm_name: Some("unscoped-tool".to_owned()),
            cli_name: Some("distinct-cli".to_owned()),
            cargo_names: BTreeMap::from([
                ("other".to_owned(), "other-crate".to_owned()),
                ("owner_crate".to_owned(), "TOOL".to_owned()),
            ]),
        };
        let dst = synthesize_dest(&no_disp).expect("no disp entangled");
        assert_eq!(dst.owner, dst.app_name_upper());
        assert_ne!(dst.cli_name.as_deref(), Some(dst.app_name.as_str()));
        assert!(dst.npm_name.as_deref().is_some_and(|n| !n.starts_with('@')));

        // Entangled display_name == app_name_upper ("ACME") with digits in display_name.
        let upper_disp = Identity {
            package_name: "acme_pkg".to_owned(),
            repo_name: "acme-pkg".to_owned(),
            app_name: "acme1".to_owned(),
            author: "Dev".to_owned(),
            email: "dev@acme.test".to_owned(),
            owner: "ACME1".to_owned(),
            display_name: Some("ACME1".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::from([
                ("root".to_owned(), "acme-pkg".to_owned()),
                ("own".to_owned(), "ACME1".to_owned()),
            ]),
        };
        let dst_up = synthesize_dest(&upper_disp).expect("upper disp");
        assert_eq!(
            dst_up.display_name.as_deref(),
            Some(dst_up.app_name_upper().as_str())
        );
        assert_eq!(dst_up.owner, dst_up.app_name_upper());

        // Cargo name tied to display_name with hyphen + owner without underscore.
        let hyphen_tied = Identity {
            package_name: "acme_pkg".to_owned(),
            repo_name: "acme-pkg".to_owned(),
            app_name: "ac".to_owned(),
            author: "Dev".to_owned(),
            email: "dev@acme.test".to_owned(),
            owner: "gluedowner".to_owned(),
            display_name: Some("Foo_Bar".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::from([
                ("disp".to_owned(), "Foo-Bar".to_owned()),
                ("own".to_owned(), "gluedowner".to_owned()),
            ]),
        };
        let dst_ht = synthesize_dest(&hyphen_tied).expect("hyphen tied");
        assert!(dst_ht.cargo_names["disp"].contains('-'));
        assert!(!dst_ht.cargo_names["own"].contains('_'));

        // Helper edge cases: with_hyphens unequal lengths, shaped_like short token & empty words,
        // maskable_alphabet, assert_equality_signature error.
        assert_eq!(super::with_hyphens("a-b", "abcd"), "abcd");
        assert_eq!(super::with_hyphens("a-b", "x_y"), "x-y");
        assert_eq!(shaped_like("tok", "---"), "tok");
        assert!(shaped_like("a", "one-two-three-four").contains('-'));
        assert!(super::maskable_alphabet('5').is_some());
        assert!(super::maskable_alphabet('Z').is_some());
        assert!(super::maskable_alphabet('!').is_none());
        assert!(super::assert_equality_signature(&no_disp, &sample_source()).is_err());
    }
}
