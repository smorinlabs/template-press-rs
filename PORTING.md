# Porting Ledger: `template-press` (Python `v5.0.0`) → `template-press-rs` (Rust)

This document tracks behavioral parity, API mapping, test traceability, deliberate
differences, and preserved quirks for the Rust port of
`smorinlabs/template-press` (`v5.0.0`, commit `48628a0`, 24,383 LOC Python, 2,130 tests)
per the `beautiful-rust` (`rust-port`) porting workflow.

## Status by Milestone

| Milestone | Scope                                                                                                             | Status   |
| --------- | ----------------------------------------------------------------------------------------------------------------- | -------- |
| **M0**    | Bootstrap from `rs-launch-blueprint` (`OV-18`), drop `crates/web`, merge `beautiful-rust` lints, baseline metrics | Complete |
| **M1**    | `safety`, `identity`, `matcher`, `languages`, `removal_types`                                                     | Complete |
| **M2**    | `pathing`, `config`, `rules`, `keep_names`, `cargo_manifest`, `node_manifest`, `inventory`                        | Pending  |
| **M3**    | `rust_text`, `pipeline`, `substitutions`                                                                          | Pending  |
| **M4**    | `engine`, `clean`, `reset`, `regen`, `remove`                                                                     | Pending  |
| **M5**    | `discovery`, `receipt`, `doctor`, `ignores`, `verify_config`, `synthesize`, `sandbox`, `verifier`                 | Pending  |
| **M6**    | CLI verbs (`rebrand`, `verify`, `clean`, `check-tools`, reserved `provision`/`status`) & differential oracle      | Pending  |
| **M7**    | R1/R2/R3 acceptance matrix, Track B safe optimizations, CLI & CI benchmarks                                       | Pending  |

## API Mapping

| Python Module (`template_press.rebrand.*`) | Rust Module (`template_press_rs_core::rebrand::*`, re-exported at crate roots)                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Notes                                                                                                                                                            |
| ------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `removal_types.py`                         | `removal_types` (`RemovalMember`, `DirectoryRemoval`, `RemovalPlan`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Pure domain types; zero extra deps                                                                                                                               |
| `safety.py`                                | `safety` (`SafetyError`, `SafeRelPath`, `HardlinkPolicy`, `FsyncPolicy`, `OwnedSandbox`, `assert_under_root`, `assert_ancestors_real`, `read_regular_nofollow`, `readlink_nofollow`, `safe_write`, `safe_write_with_sync`, `chmod_nofollow`, `write_control`, `safe_mkdir`, `safe_rename`, `rename_noreplace`, `require_rename_noreplace_host_support`, `require_rename_noreplace_support`, `rename_noreplace_best_effort`, `scrubbed_git_env`, `git_hardening_args`, `refuse_unsafe_root`, `is_regular_lstat`, `closure_remedy_argv`) | Zero-`unsafe` via `rustix::fs` (`openat`, `statat`, `fstat`, `readlinkat`, `fchmod`, `renameat_with(RenameFlags::NOREPLACE)`); explicit enums replace bare bools |
| `identity.py`                              | `identity` (`ValidationError`, `Identity`, `DisplayForms`, `PressHistoryState`, validators, linear-time `find_token_spans`/`find_token_span_from`/`token_occurs`/`occurs`/`replace_token`, `display_forms`, `distinct_hyphen_form`, `field_renames_paths`, `pair_renames_paths`, `cargo_ident`, `cargo_field_values`, `cargo_name_pairs`, `cargo_bin_env_pairs`, `cargo_split_roles`, `cargo_split_problems`, `cargo_identity_problem`)                                                                                                | Explicit ASCII/UTF-8 boundary matcher guarantees linear-time scanning; `BTreeMap` replaces `dict` for deterministic ordering                                     |
| `matcher.py`                               | `matcher` (`MatchMode`, `OccurrenceKind`, `identity_pattern_key`, `find_occurrences`, `classify_occurrence`)                                                                                                                                                                                                                                                                                                                                                                                                                           | Case-sensitive `lower->UPPER` camelCase right boundary preserved without regex lookahead                                                                         |
| `languages.py`                             | `languages` (`Language`, `DetectedLanguage`, `LanguageDecision`, `detect_languages`, `check_target_languages`, `render_ignored_languages`)                                                                                                                                                                                                                                                                                                                                                                                             | Gated under `#[cfg(feature = "config")]` so `--no-default-features` stays TOML/JSON-free; includes nesting-depth guard for adversarial manifests                 |

## Test Mapping

| Python Test File                                            | Rust Test Module                                 | Notes                                                                                                                                                  |
| ----------------------------------------------------------- | ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `tests/rebrand/test_safety.py`                              | `crates/core/src/rebrand/safety.rs` (`tests`)    | Hostile `SafeRelPath`, containment, symlink/hardlink/FIFO refusal, atomic `rename_noreplace`, real `git` env & `-c` hardening, `OwnedSandbox` teardown |
| `tests/rebrand/test_identity.py` & `test_cargo_identity.py` | `crates/core/src/rebrand/identity.rs` (`tests`)  | All 11 validators, token boundary rules, `DisplayForms`, `distinct_hyphen_form`, Cargo role/ident/bin-env/split validation                             |
| `tests/rebrand/test_matcher.py`                             | `crates/core/src/rebrand/matcher.rs` (`tests`)   | Exact/boundary/substring modes, camelCase right boundary, Unicode spans, `classify_occurrence`                                                         |
| `tests/rebrand/test_languages.py`                           | `crates/core/src/rebrand/languages.rs` (`tests`) | Manifest detection, UTF-8 BOM, malformed/deeply-nested/symlink/directory refusal, multi-language & `[[remove]]` conflicts                              |

## Deliberate Differences

- **Binary name:** Ships primary binary `tpress` (matching Python `template-press`'s documented `tpress` alias) so it can run side-by-side with Python `press` during differential testing and benchmarking.
- **Platform order:** Linux and macOS are implemented and gated in CI first; Windows `MoveFileExW` no-replace support is deferred until CLI/CI benchmarks justify adding Windows CI coverage.
- **Safety boundary:** Workspace enforces `unsafe_code = "forbid"` via `[workspace.lints.rust]`. POSIX no-follow descriptor operations (`openat`, `statat`, `fstat`, `readlinkat`, `fchmod`) and atomic no-replace renames (`renameat2` / `renameatx_np`) use `rustix` instead of Python `ctypes`.
- **Linear-time matching:** Python `re` lookaround/backreference patterns are implemented via `regex` / `aho-corasick` plus explicit UTF-8/ASCII boundary helpers for guaranteed linear-time scanning.
- **Strong domain types:** Bare boolean parameters in Python (`refuse_hardlinks: bool`, `already_pressed: bool`, `substring_mode`) are modeled as explicit enums (`HardlinkPolicy`, `FsyncPolicy`, `PressHistoryState`, `MatchMode`).

## Preserved Quirks

- **M1 `SafeRelPath`:** Rejects `.git` variants including mixed case (`.GIT`), Windows trailing dots/spaces (`.git.`, `.git `), and 8.3 shortnames (`git~1`, `.git~1`), while `from_os_path` on Unix permits literal `:` in filenames just like Python `SafeRelPath.from_os_path`.
- **M1 `Identity::validate_owner`:** Allows leading digits (e.g. `42labs`) and disallows consecutive hyphens (`--`), trailing hyphens, or length > 39.
- **M1 `matcher::find_occurrences`:** `Boundary` mode uses a case-insensitive core pattern with a case-sensitive right boundary that permits lowercase-to-uppercase camelCase transitions (matching `DemoWidgetRouter` at `DemoWidget`), while blocking uppercase-to-uppercase (`MYAPPFOO`).
- **M1 `languages::detect_languages`:** Strips UTF-8 BOM from `package.json`, accepts `[workspace]`-only `Cargo.toml`, ignores manifests missing their identity section (`[project]` / `"name"` / `[package]`/`[workspace]`), and refuses symlinks/directories/malformed files.

## Verification Log

- **Phase 0 (PR #1, commit `013c07d`):** Stamped from `smorinlabs/rs-launch-blueprint` (`45aa2969`); all 33 GitHub checks passed (`ci-ok`, `press-verify`, `msrv-floor`, `semver-checks`, `install-smoke`, `coverage`, `hygiene`, `CodeQL`).
- **M0 (PR #2, commit `4e94989`):** Dropped `crates/web` + OpenAPI/Docker jobs, merged `beautiful-rust` lints, added `PORTING.md` and `docs/benchmarks/baseline.md`; all 22 GitHub Actions checks passed (`ci-ok` 2m 15s, macOS 1m 48s, Ubuntu 2m 00s).
