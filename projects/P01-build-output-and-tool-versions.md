# [x] Project P01: Smaller build output and optional tool managers

**References**

- **Trunk:** [PROJECTS.md](../PROJECTS.md)
- **Prior art:** [`rs-launch-blueprint`](https://github.com/smorinlabs/rs-launch-blueprint), projects P14 and P15

**Goal/Requirement**: Keep `target/` small, make it easy to clean, and give mise
and Flox users the pinned tools.

**Out of Scope**

- Sharing one `target/` between worktrees, or a compiler cache
- Release builds and the published crates

### Tests & Tasks

- [x] [P01-TS01] `[profile.dev]`, `debugging`, and `profiling` have the agreed settings
- [x] [P01-TS02] `just build` passes its profile and arguments to Cargo unchanged
- [x] [P01-TS03] VS Code launch targets exist and use the `debugging` profile
- [x] [P01-T01] Leave debug info out of everyday builds, and add `just build`
- [x] [P01-TS04] Cleanup keeps third-party packages, never breaks a running build, and touches only Cargo's folders
- [x] [P01-T02] Add `just clean`, `just clean-all`, cleanup after a version change, and a size warning
- [x] [P01-TS05] `just seed-target` copies only third-party packages, and refuses unsafe sources
- [x] [P01-T03] Add `just seed-target`
- [x] [P01-TS06] The pre-push secret scan covers exactly the pushed commits
- [x] [P01-T04] Scan pushed commits only, and accept newer `lefthook` versions
- [x] [P01-TS07] The drift check reports every kind of version mismatch
- [x] [P01-T05] Add `mise.toml`, a Flox environment, and `just check-tool-drift`

### Automated Verification

- `just check` passes
- `cargo test --no-run --workspace --locked` leaves 1,200 MiB in `target/`, down
  from 1,988 MiB
