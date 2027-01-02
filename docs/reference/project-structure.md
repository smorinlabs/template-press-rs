# Project Structure

This page maps the repository. [ADR 0001](../adr/0001-library-first-workspace-topology.md) explains why the
library and the program are separate crates.

## Crates

```text
Cargo.toml                  # Workspace root and the `template-press` library crate
Cargo.lock                  # Committed lockfile
clippy.toml                 # APIs that the root library must not use
src/
  lib.rs                    # The library's public API, re-exported from `template-press-core`
  internal.rs               # Private helper that proves modules cannot be imported directly
crates/
  core/                     # `template-press-core`: the rename engine
    src/rebrand/            # Rules, identity, planning, renaming, checking, and file safety
  cli/                      # `template-press-cli`: the `press` program
    src/args.rs             # Command-line options
    src/app.rs              # Runs a command, handles `--quiet`, and reports errors
    src/rebrand_cmd.rs      # `press rebrand`
    src/self_removal.rs     # Removes `press` from the new project
    src/verify_cmd.rs       # `press verify`
    src/check_tools_cmd.rs  # `press check-tools`
    src/clean_cmd.rs        # `press clean`
    src/telemetry.rs        # Logs on stderr and in the log file
    src/crash_sink.rs       # Crash records
    build.rs                # Target platform and compiler for `press version`
```

Each crate has its own `README.md`, license copies, and `clippy.toml`.

## Tests

```text
tests/                      # Library and repository checks
  workspace_edges.rs        # Crate dependencies and boundaries
  properties.rs             # Generated inputs for the rename engine
  *_contract.rs             # Justfile, workflows, releases, docs, and community files
  press_source.rs           # `press/press-source.toml` matches the Cargo manifests
  repo_hygiene.rs           # Tool and editor configuration
crates/cli/tests/
  cli/                      # Runs the built `press` program
  options.rs                # Every option has an effect
  press_cli.rs              # `rebrand`, `verify`, `clean`, and `check-tools`
  self_remove.rs            # Removing `press` from the new project
  acceptance.rs             # Presses whole Python, Node, and Rust projects
  telemetry_contract.rs     # Log formats, masking, and file rotation
  help_snapshots.rs         # Help text
```

## Configuration

| File or folder                                                             | Role                                                                |
| -------------------------------------------------------------------------- | ------------------------------------------------------------------- |
| `Makefile` / `Justfile`                                                    | Bootstrap (`rustup` and `just`) and the task runner.                |
| `rust-toolchain.toml`                                                      | Pinned Rust version and components.                                 |
| `mise.toml`, `.flox/`                                                      | Optional: the same dev tools for mise and Flox users (ADR 0002).    |
| `rustfmt.toml`, `clippy.toml`, `deny.toml`                                 | Rust formatting, linting, and dependency policy.                    |
| `dprint.json`, `sgconfig.yml`, `rules/`                                    | Formatting of other files, and `ast-grep` security rules.           |
| `lefthook.yml`, `committed*.toml`, `.gitmessage`                           | Git hooks and commit message rules.                                 |
| `.gitleaks.toml`, `.editorconfig`, `.yamllint`, `typos.toml`, `zizmor.yml` | Hygiene and security checks.                                        |
| `.config/nextest.toml`, `.cargo/audit.toml`                                | Test runner and advisory configuration.                             |
| `release-please-config.json`, `dist-workspace.toml`, `ci/`                 | Releases, binary builds, and the expected contents of each package. |
| `press/`, `.claude/`, `.agents/`                                           | This repository's own Template Press rules, and agent instructions. |
| `book.toml`, `lychee.toml`, `docs/`                                        | Documentation site, link checks, and the documentation.             |
