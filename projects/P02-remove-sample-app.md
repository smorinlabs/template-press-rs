# [x] Project P02: Remove the starter sample app (v7.0.0)

**References**

- **Trunk:** [PROJECTS.md](../PROJECTS.md)

**Goal/Requirement**: `press` ships only what Template Press uses. The sample project manager that came
with `rs-launch-blueprint` is gone, and every option that remains works on the real commands.

**Out of Scope**

- Changes to how `rebrand`, `verify`, `clean`, and `check-tools` treat a repository
- `provision` and `status`, which are reserved Template Press names

### Tests & Tasks

- [x] [P02-TS01] Removed commands and options are rejected, and `press --help` lists only real commands
- [x] [P02-TS02] `--quiet` prints only warnings, errors, and requested results
- [x] [P02-TS03] Logging and color options take effect on the real commands
- [x] [P02-T01] Remove the sample commands, options, and terminal code from the CLI
- [x] [P02-T02] Connect the quiet, logging, and color options to the real commands
- [x] [P02-T03] Remove the sample domain, web client, token, and settings code from the libraries
- [x] [P02-T04] Remove unused dependencies and features
- [x] [P02-T05] Rewrite the documentation, including a rules reference, and correct the crate metadata

### Automated Verification

- `just check` passes
- `press verify` gives the same results as 6.1.0 on the three launch blueprints
