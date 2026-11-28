# Porting Ledger: `template-press` (Python `v5.0.0`) → `template-press-rs` (Rust)

This document tracks behavioral parity, API mapping, test traceability, deliberate
differences, and preserved quirks for the Rust port of
`smorinlabs/template-press` (`v5.0.0`, commit `48628a0`, 24,383 LOC Python, 2,130 tests)
per the `beautiful-rust` (`rust-port`) porting workflow.

## Status by Milestone

| Milestone | Scope                                                                                                             | Status   |
| --------- | ----------------------------------------------------------------------------------------------------------------- | -------- |
| **M0**    | Bootstrap from `rs-launch-blueprint` (`OV-18`), drop `crates/web`, merge `beautiful-rust` lints, baseline metrics | Complete |
| **M1**    | `safety`, `identity`, `matcher`, `languages`, `removal_types`                                                     | Pending  |
| **M2**    | `pathing`, `config`, `rules`, `keep_names`, `cargo_manifest`, `node_manifest`, `inventory`                        | Pending  |
| **M3**    | `rust_text`, `pipeline`, `substitutions`                                                                          | Pending  |
| **M4**    | `engine`, `clean`, `reset`, `regen`, `remove`                                                                     | Pending  |
| **M5**    | `discovery`, `receipt`, `doctor`, `ignores`, `verify_config`, `synthesize`, `sandbox`, `verifier`                 | Pending  |
| **M6**    | CLI verbs (`rebrand`, `verify`, `clean`, `check-tools`, reserved `provision`/`status`) & differential oracle      | Pending  |
| **M7**    | R1/R2/R3 acceptance matrix, Track B safe optimizations, CLI & CI benchmarks                                       | Pending  |

## API Mapping

| Python Module (`template_press.rebrand.*`)  | Rust Module (`template_press_rs_core::*` / `template_press_rs_cli::*`) | Notes |
| ------------------------------------------- | ---------------------------------------------------------------------- | ----- |
| _(populated as each milestone M1–M6 lands)_ |                                                                        |       |

## Test Mapping

| Python Test File                            | Rust Test File / Module | Parity Count |
| ------------------------------------------- | ----------------------- | ------------ |
| _(populated as each milestone M1–M6 lands)_ |                         |              |

## Deliberate Differences

- **Binary name:** Ships primary binary `tpress` (matching Python `template-press`'s documented `tpress` alias) so it can run side-by-side with Python `press` during differential testing and benchmarking.
- **Platform order:** Linux and macOS are implemented and gated in CI first; Windows `MoveFileExW` no-replace support is deferred until CLI/CI benchmarks justify adding Windows CI coverage.
- **Safety boundary:** Workspace enforces `unsafe_code = "forbid"` via `[workspace.lints.rust]`. POSIX no-follow descriptor operations (`openat`, `statat`, `fstat`, `readlinkat`, `fchmod`) and atomic no-replace renames (`renameat2` / `renameatx_np`) use `rustix` instead of Python `ctypes`.
- **Linear-time matching:** Python `re` lookaround/backreference patterns are implemented via `regex` / `aho-corasick` plus explicit UTF-8/ASCII boundary helpers for guaranteed linear-time scanning.

## Preserved Quirks

- _(recorded per milestone as subtle behaviors from Python `template-press` `v5.0.0` are pinned by ported tests)_

## Verification Log

- **Phase 0 (PR #1, commit `013c07d`):** Stamped from `smorinlabs/rs-launch-blueprint` (`45aa2969`); all 33 GitHub checks passed (`ci-ok`, `press-verify`, `msrv-floor`, `semver-checks`, `install-smoke`, `coverage`, `hygiene`, `CodeQL`).
