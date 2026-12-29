# Testing and Coverage

`template-press` pairs `cargo-nextest` for fast isolated test execution
with property-based tests, golden snapshots, hand-written fakes, built-binary
CLI verification, OpenAPI contract fuzzing, and LLVM source-based coverage
gates (`R32`–`R35`, `R48`, `R83`).

## Test Suites & Commands

```bash
just test-changed         # Fast inner loop: diff-scoped nextest (`[profile.tdd]`, docs-only exit 0)
just test-prepush         # Outer loop: single-pass `--workspace` tests + doctests (`live` excluded)
just check-fast           # Quick edit-loop check: Clippy + single-pass nextest once
just test                 # Full 6-pass matrix: default ci-code, all-features + 4 doctest passes
just test-slow            # Ignored slow tests (`slow::` filter)
just test-live            # Ignored live tests (`live::`, e.g. Template Press acceptance)
just test-all             # Full suite including slow, live, and doc tests
```

`just test-changed [base]` inspects staged, unstaged, deleted, and untracked
changes vs `HEAD` (falling back to `<merge-base>..HEAD` on a clean tree),
always compiles with unified `--workspace` to avoid Cargo feature-unification
recompiles, keeps `tests/`-only edits scoped to the owning crate without
reverse-dependent fan-out, routes non-`.rs` contracts (including `pyproject.toml`,
`npm/**`, `lefthook.yml`, `Justfile`, `docs/**`, and `release-please-*`) to
`ci-contracts`, and exits `0` on pure docs-only diffs (`README.md`, `PORTING.md`,
`CHANGELOG.md`, `PROJECTS.md`, `projects/**`). Pass `--dry-run`,
`--list-packages`, or `--json` to inspect the computed selection without
executing tests.

Filter a single test file via `just test`, or invoke `cargo nextest` directly
for filter expressions containing parentheses (so the shell preserves quotes):

```bash
just test --test error_contract
cargo nextest run --locked --workspace --features web -E 'test(idempotency)'
```

## Test Tiers & Doubles (`R32`, `R33`, `R48`)

- **Unit & domain tests:** live alongside modules in `crates/core`, `crates/cli`,
  `crates/web`, and `src/`, using the shipped `InMemoryProjectsPort` and
  `RecordingPort<P>` spy rather than mocking HTTP clients.
- **Built-binary CLI integration tests (`tests/cli/`):** invoke the compiled
  `CARGO_BIN_EXE_press` binary via `assert_cmd` and `predicates`, verifying
  real argv parsing, exit codes, stdout/stderr separation, and `insta` golden
  snapshots.
- **Property-based testing (`tests/properties.rs`):** exercises invariants across
  generated inputs with `proptest 1.11.0`.
- **HTTP transport boundary tests (`tests/http_adapter_boundary.rs`):** test
  `UreqProjectsAdapter` against a local `httpmock 0.8.3` server.
- **Optional trait mocking (`--features mock`):** enables `mockall 0.15.0`
  automock support on `ProjectsPort` without adding `mockall` to default builds.
- **Repository contract & hygiene meta-tests:** `tests/workspace_edges.rs`,
  `tests/justfile_contract.rs`, `tests/repo_hygiene.rs`, `tests/workflows_contract.rs`,
  `tests/release_contract.rs`, `tests/community_contract.rs`, `tests/press_source.rs`,
  `tests/build_output_contract.rs`, and `tests/docs_contract.rs` keep configuration, hooks, workflows, and docs in
  lockstep.
- **Timeouts & CI/TDD profiles:** `.config/nextest.toml` sets a 60-second
  per-test timeout and defines `tdd` (terse failure-only output for
  `just test-changed`), `ci`, `ci-code` (feature-sensitive library, CLI, and
  acceptance tests), and `ci-contracts` (the 9 feature-invariant repo, workflow,
  docs, and packaging contract suites run 1x on `ubuntu-latest`).

## Coverage (`cargo-llvm-cov`, `R35`)

Coverage thresholds live in exactly one place — `coverage_fail_under` in
`Justfile` (`95%` lines, `95%` functions, `90%` regions):

```bash
just coverage
```

`just coverage` cleans stale profraw files, runs one instrumented pass across
`--workspace --all-features`, generates HTML (`target/llvm-cov/html/index.html`)
and LCOV (`target/llvm-cov/lcov.info`) reports, and enforces the floors last so
reports are always written even when a threshold fails.

## Weekly Freshness Canary (`R34`)

`.github/workflows/canary.yml` runs every Tuesday (`05:17 UTC`) and on manual
`workflow_dispatch` with no cache and no PR trigger across three legs:

1. `latest-deps-linux` (`ubuntu-latest`, `stable` after `cargo update`)
2. `latest-deps-macos` (`macos-latest`, `stable` after `cargo update`)
3. `next-toolchain-linux` (`ubuntu-latest`, `beta` against locked `Cargo.lock`)

Scheduled failures open or update a single issue labeled `canary`.
