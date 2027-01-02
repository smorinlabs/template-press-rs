# [x] Project P05: Close the remaining gaps in `press verify` (v7.1.2)

**References**

- **Trunk:** [PROJECTS.md](../PROJECTS.md)
- **Successor of:** [P04](P04-verify-matches-rebrand.md)
- **Prior art:** [Audit of `press verify`](../docs/research/0001-press-verify-audit.md)

**Goal/Requirement**: A new project that `press` made passes `press verify` only if it still works as a template.
Nothing that `press rebrand` refuses late passes `press verify`.

**Out of Scope**

- Stricter checks of `[[verify.ignore]]` entries (F7)
- Plurals, encoded names, and names split across lines (rest of F9)
- Removing `press` from new projects (P03)

### Tests & Tasks

- [x] [P05-TS01] Each gap has a test that failed on v7.0.2
- [x] [P05-T01] Check the rules in pressed projects, and accept `{package_name}` in `[[edit]]` and `[[reset]]` paths
- [x] [P05-T02] Search UTF-16 files (F9)
- [x] [P05-T03] Report a leftover author or email address before anything is written (F8)
- [x] [P05-T04] List submodules as not verified instead of failing (F6)
- [x] [P05-T05] Print JSON when `press verify --json` exits with `2` (F10)
- [x] [P05-T06] Update the version in the README's CI example with each release (F11)
- [x] [P05-T07] Suggest a `cargo_names` table only where it can work (#67)
- [x] [P05-T08] Refuse a missing name before writing when no command can supply it
- [x] [P05-T09] Fail `press verify` when a rule path contains a name that `press` replaces
- [x] [P05-T10] Accept `{package_name}` in `[[regenerate]]` folders and names that only a command writes, and suggest
      only valid matching names (#75)
- [x] [P05-T11] Stop if files change while `press` reads them (#73)
- [x] [P05-T12] Refuse a generated folder that spells out the old package name before anything is written (#76)

### Automated Verification

- `just check` passes
- `cargo semver-checks` finds no breaking change

### Manual Verification

- Press each launch blueprint with same-shape, one-word, and unrelated names
