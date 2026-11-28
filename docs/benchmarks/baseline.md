# Performance Baseline: Python `template-press` vs. Rust `template-press-rs`

This baseline captures real measured timings prior to porting the engine so every
milestone and optimization is evaluated against reproducible evidence.

## 1. Python `template-press` `v5.0.0` Baseline (`48628a0`)

| Surface                                           | Workload / Runner                                                       | Measured Duration                                                             | Source                         |
| ------------------------------------------------- | ----------------------------------------------------------------------- | ----------------------------------------------------------------------------- | ------------------------------ |
| **`press verify` in CI**                          | `smorinlabs/rs-launch-blueprint` (9,739 tracked files, `ubuntu-latest`) | **3m 49s job** (**3m 39s / 219s** in `press verify` step; 6s checkout + `uv`) | Run `46180167260`              |
| **`press verify` in CI**                          | `smorinlabs/template-press-rs` (~300 tracked files, `ubuntu-latest`)    | **33s total job**                                                             | Run `46188481114`              |
| **`template-press` self-CI (Ubuntu tests)**       | 2,130 pytest tests (`-n auto`, `blacksmith-4vcpu-ubuntu-2404`)          | **2m 21s** (141s)                                                             | Run `46157820111`              |
| **`template-press` self-CI (macOS tests)**        | 2,130 pytest tests (`-n auto`, `blacksmith-6vcpu-macos-latest`)         | **4m 16s** (256s)                                                             | Run `46157820111`              |
| **`template-press` self-CI (`ci-ok` wall-clock)** | Full PR/main CI                                                         | **5m 08s** (308s)                                                             | Run `46157820111`              |
| **`template-press` Windows tests**                | Historical P11A full suite (now manual-only)                            | **6m 20s – 9m 13s** (379s–553s)                                               | `template-press/projects/P11A` |

## 2. Rust `template-press-rs` Day-0 Baseline (Pre-Slim Blueprint, Cold Cache)

Measured on PR #1 (`46188481071`, `ubuntu-latest` + `macos-latest`, 100% cold Cargo cache,
prior to dropping `crates/web` — 443 locked crates in `Cargo.lock`):

| Job                          | Runner          | Cold Duration |
| ---------------------------- | --------------- | ------------- |
| `plan`                       | `ubuntu-latest` | 6s            |
| `hygiene`                    | `ubuntu-latest` | 23s           |
| `workflow-lint`              | `ubuntu-latest` | 9s            |
| `semver-checks`              | `ubuntu-latest` | 12s           |
| `msrv-floor`                 | `ubuntu-latest` | 1m 21s        |
| `install-smoke`              | `ubuntu-latest` | 1m 59s        |
| `coverage`                   | `ubuntu-latest` | 2m 24s        |
| `check (ubuntu-latest)`      | `ubuntu-latest` | 3m 27s        |
| `check (macos-latest)`       | `macos-latest`  | 5m 29s        |
| **`ci-ok` total wall-clock** | —               | **5m 44s**    |

## 2b. Rust `template-press-rs` M0 Post-Slim Baseline (3-Crate Workspace, Warm Cache)

Measured on PR #2 (`feat/m0-slim-workspace-and-lints`, 367 locked crates after dropping
`crates/web`, `axum`, `tokio` server deps, and OpenAPI/Docker jobs):

| Job                          | Runner          | Warm Duration | vs. Day-0 Cold | vs. Python `template-press`  |
| ---------------------------- | --------------- | ------------- | -------------- | ---------------------------- |
| `plan`                       | `ubuntu-latest` | 6s            | —              | —                            |
| `hygiene`                    | `ubuntu-latest` | 21s           | −2s            | —                            |
| `workflow-lint`              | `ubuntu-latest` | 7s            | −2s            | —                            |
| `semver-checks`              | `ubuntu-latest` | 7s            | −5s            | —                            |
| `msrv-floor`                 | `ubuntu-latest` | 46s           | −35s           | —                            |
| `install-smoke`              | `ubuntu-latest` | 31s           | −1m 28s        | —                            |
| `coverage`                   | `ubuntu-latest` | 1m 13s        | −1m 11s        | —                            |
| `check (ubuntu-latest)`      | `ubuntu-latest` | 2m 00s        | −1m 27s        | **−21s** (vs. 2m 21s)        |
| `check (macos-latest)`       | `macos-latest`  | 1m 48s        | −3m 41s        | **2.4× faster** (vs. 4m 16s) |
| **`ci-ok` total wall-clock** | —               | **2m 15s**    | **−3m 29s**    | **2.3× faster** (vs. 5m 08s) |

## 3. Two-Track Benchmark Protocol (M7)

1. **Track A (`v1-parity`):** Exact algorithmic and I/O parity with Python `template-press`
   (including per-file `fsync`, no-follow `openat`, hardened `git`, sequential scans) to
   isolate compiled Rust vs. CPython speedup.
2. **Track B (`v1-opt`):** Safety-preserving optimizations benchmarked individually:
   - Skip `fsync` inside throwaway `press verify` sandboxes (real `rebrand` keeps `fsync`),
   - Cached `rustix` `dir_fd` hierarchy traversal (keeping `O_NOFOLLOW` per hop),
   - Parallel read-only scanning (`rayon`) with deterministic output ordering,
   - Multi-pattern `aho-corasick` / `RegexSet` token matching.
3. **Attribution:** Every CLI benchmark decomposes wall-clock into (a) in-process `tpress`
   CPU/FS time, (b) `git` subprocess time, and (c) external `[[regenerate]]`/`[[edit]]`
   command time.
