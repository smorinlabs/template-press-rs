//! Search a pressed project for the template's names, as strictly as `press verify` does.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use anyhow::Result;
use template_press::{
    Identity, Rules, ScanOptions, SurfaceSnapshot, VerifyConfig, apply_ignores, build_forward_map,
    capture_surface_snapshot, is_regular_lstat, load_verify_config, scan_pressed,
};

use crate::verify_cmd::{scan_scope, splitlines_py, write_findings};

/// What the search needs from the template, read before the press changes it.
pub(crate) struct OldNameSearch {
    config: VerifyConfig,
    template: SurfaceSnapshot,
    /// Lines of each file that `[[verify.ignore]]` names, because `anchor` refers to them.
    ignored_files: BTreeMap<String, Vec<String>>,
}

impl OldNameSearch {
    pub(crate) fn prepare(target: &Path) -> Result<Self> {
        let config = load_verify_config(target)?;
        let mut ignored_files = BTreeMap::new();
        for ignore in &config.ignores {
            let path = target.join(&ignore.file);
            if is_regular_lstat(&path)
                && let Ok(text) = String::from_utf8(std::fs::read(&path)?)
            {
                ignored_files.insert(ignore.file.clone(), splitlines_py(&text));
            }
        }
        Ok(Self {
            config,
            template: capture_surface_snapshot(target)?,
            ignored_files,
        })
    }

    /// Report old names left in `target`, and return whether there are any.
    pub(crate) fn report_leftovers(
        &self,
        target: &Path,
        source: &Identity,
        dest: &Identity,
        rules: &Rules,
        renamed: &[(String, String)],
        stderr: &mut dyn Write,
    ) -> Result<bool> {
        let (fields, substring_fields): (Vec<String>, BTreeSet<String>) =
            scan_scope(&self.config, source, rules);
        let findings = scan_pressed(
            target,
            source,
            dest,
            &ScanOptions {
                fields: &fields,
                substring_fields: &substring_fields,
                rules,
                renamed,
                source_snapshot: Some(&self.template),
            },
        )?;
        // An unused entry is not a problem here: `press verify` reports it on the template.
        let (leftovers, _unused) = apply_ignores(
            &findings,
            &self.config.ignores,
            build_forward_map(renamed),
            |file, line| {
                self.ignored_files
                    .get(file)?
                    .get(line.checked_sub(1)?)
                    .cloned()
            },
        )?;
        if leftovers.is_empty() {
            return Ok(false);
        }
        let _ = writeln!(
            stderr,
            "error: old names remain in the new project \u{2014} no receipt written:"
        );
        write_findings(&leftovers, source, stderr);
        Ok(true)
    }
}
