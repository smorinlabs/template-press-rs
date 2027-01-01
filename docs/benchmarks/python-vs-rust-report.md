# Python `template-press` vs. Rust `template-press-rs` Benchmark & CI Report

This report compares [`smorinlabs/template-press`](https://github.com/smorinlabs/template-press)
(Python `v5.0.0`, commit `48628a0`) against the zero-`unsafe` Rust port
[`smorinlabs/template-press-rs`](https://github.com/smorinlabs/template-press-rs) (`tpress`)
across real-world repositories, end-to-end `rebrand` runs, self-repository CI, and downstream
consumer `press-verify.yml` CI.

---

## 1. Executive Summary

- **Correctness parity:** **100% byte-for-byte / JSON parity** verified against Python
  `template-press==5.0.0` across 5 real repositories (19 to 9,750 tracked files) on
  `verify --json` and across Python, multi-crate Cargo, and scoped Node fixtures on full
  `rebrand` (including `press/press-source.toml` and timestamp-normalized `press/press-receipt.toml`).
- **`verify` wall-clock speedup (Track B `v1-opt` vs. Python venv `press`):**
  - **9.6×–9.8× faster** on 9,750-file `rs-launch-blueprint` (**120.93s → 12.60s**; in-process
    engine work drops from **~100s → 5.59s**, ~18× faster; **56.2%** of remaining wall time is
    external `git` subprocesses).
  - **5.2× faster** on 290-file `template-press-rs` (**13.41s → 2.59s**).
  - **3.9×–4.0× faster** on 354–377-file `py-launch-blueprint` / `ts-launch-blueprint`
    (**6.15s → 1.54s**, **6.17s → 1.59s**).
  - **1.75× faster** on 19-file `mcp-launch-blueprint` (**1.05s → 0.60s**, dominated by `git`).
- **`rebrand` wall-clock speedup (with full POSIX `fsync(2)` durability preserved):**
  - **3.08× faster** on `rebrand --dry-run` of 354-file `py-launch-blueprint` (**6.23s → 2.02s**).
  - **1.58×–1.64× faster** on 51–101-file end-to-end `rebrand` (**4.11s → 2.51s**,
    **4.39s → 2.77s**), including the post-apply private-sandbox `verify` gate.
- **CLI cold startup:** **4.5ms** (`tpress --version`) vs. **63.0ms** (venv `press --help`,
  **14× faster**) and **77.6ms** (`uv run press --help`, **17× faster**).
- **CI impact:**
  - **Downstream `press-verify.yml`:** Eliminates Python/`uv` bootstrap (~13s in CI) and cuts
    large-repo verification from **152s–219s** down to **~15–20s** projected (**~8–10× faster**).
  - **Self-repository CI:** `template-press-rs` runs on standard GitHub-hosted runners in
    **1m 51s** (`ubuntu-latest`, 2 test passes + clippy + docs) and **1m 18s** (`coverage`), vs.
    Python `template-press`'s **2m 21s** (Ubuntu) and **4m 16s** (macOS) on paid Blacksmith
    runners (**4.8× faster per Ubuntu test pass**).
- **Windows support recommendation:** **Worth adding if and only if downstream consumer repos or
  contributors run `tpress` natively on Windows.** On Linux/macOS CI alone, Windows is
  unnecessary; however, the Rust core already isolates Unix syscalls cleanly in `safety.rs` and
  `inventory.rs`, so adding native Windows (`MoveFileExW`, `windows-sys`) is bounded (~3–5 days)
  and avoids the 6–9 minute Python Windows CI tax if opt-in/targeted. See Section 7.

---

## 2. Methodology & Test Environment

- **Machine:** Apple M4 Pro (14 CPU cores, 64 GB RAM), macOS `27.2.1` (`arm64`)
- **Toolchains:** `rustc 1.100.1`, `Python 3.13.14`, `uv 0.11.29`, `git 2.54.0`
- **Python baseline:** `smorinlabs/template-press` `v5.0.0` (`48628a0`), invoked directly via its
  pre-built `.venv/bin/press` binary (excluding `uv` wrapper overhead to give Python the strongest
  fair baseline; `uv run` startup overhead is reported separately).
- **Rust builds:** `cargo build --release --locked --bin tpress` (`LTO`/optimized release profile).
- **Timing protocol:** 3 iterations per workload (reporting median wall-clock via Python
  `time.perf_counter()` and median `user`/`sys` CPU via `/usr/bin/time -p`; Track A ran 1
  iteration on 9,750-file `rs-launch-blueprint` due to >2 min wall time per side; Track B final
  ran 3 iterations on every workload including `rs-launch-blueprint`).
- **Git subprocess attribution:** Measured with a compiled C `git` shim (`clock_gettime(CLOCK_MONOTONIC)`,
  <0.1ms overhead per spawn) logging every `git` subcommand invocation and duration.

---

## 3. Track A (`v1-parity`) vs. Python `v5.0.0`

Track A implements the exact Python algorithm (sequential walks, per-file durable sync, hardened
`git` double-capture snapshots, bounded 512-entry matcher regex cache matching Python `re._cache`).

| Workload                      | Files | Python `v5.0.0` Wall (`user` / `sys`) | Rust Track A Wall (`user` / `sys`) | Wall Speedup | User CPU Speedup | Parity |
| ----------------------------- | ----: | ------------------------------------: | ---------------------------------: | -----------: | ---------------: | :----: |
| `verify mcp-launch-blueprint` |    19 |             1.05s (`0.47s` / `0.43s`) |          1.20s (`0.44s` / `0.43s`) |        0.88× |            1.07× |  PASS  |
| `verify template-press-rs`    |   290 |           13.41s (`10.43s` / `2.47s`) |          9.54s (`3.47s` / `3.61s`) |        1.41× |        **3.01×** |  PASS  |
| `verify py-launch-blueprint`  |   354 |             6.15s (`3.11s` / `2.48s`) |          7.61s (`1.77s` / `2.65s`) |        0.81× |        **1.76×** |  PASS  |
| `verify ts-launch-blueprint`  |   377 |             6.17s (`3.60s` / `2.11s`) |          7.43s (`1.74s` / `2.69s`) |        0.83× |        **2.07×** |  PASS  |
| `verify rs-launch-blueprint`  | 9,750 |         120.93s (`93.43s` / `25.77s`) |      139.16s (`13.62s` / `59.35s`) |        0.87× |        **6.86×** |  PASS  |
| `rebrand synthetic-100`       |   101 |             4.11s (`1.77s` / `1.79s`) |         10.47s (`1.65s` / `2.37s`) |        0.39× |            1.07× |  PASS  |
| `rebrand rust-workspace-50`   |    51 |             4.39s (`1.96s` / `1.84s`) |          4.78s (`1.57s` / `1.67s`) |        0.92× |            1.25× |  PASS  |
| `dry-run py-launch-blueprint` |   354 |             6.23s (`2.98s` / `2.44s`) |          4.17s (`1.75s` / `1.80s`) |    **1.50×** |        **1.70×** |  PASS  |

### Key Finding: Why Track A Was Slower on macOS Despite 6.86× Less User CPU

Track A uncovered two major systems-level findings before any algorithmic optimization:

1. **macOS `File::sync_all()` (`F_FULLFSYNC`) vs. Python `os.fsync()` (POSIX `fsync(2)`):**
   - Rust's `std::fs::File::sync_all()` on macOS invokes `fcntl(fd, F_FULLFSYNC)`, forcing a full
     APFS/NVMe drive-cache barrier flush (~15ms/file), whereas Python's `os.fsync(fd)` invokes
     POSIX `fsync(2)` (~0.05ms/file).
   - On 9,750-file `rs-launch-blueprint`, `wall - (user + sys)` was **66.2 seconds of pure NVMe
     flush wait** inside throwaway verification sandbox files! On `rebrand synthetic-100`, it added
     **6.45 seconds** of disk wait (making Track A 0.39× on macOS despite using less user CPU).
   - On `dry-run py-launch-blueprint` (zero file writes), Track A was immediately **1.50× faster**.
2. **Regex cache parity (`matcher.rs`):**
   - Python's `re` module ships a built-in 512-entry LRU regex cache (`re._cache`). An initial
     uncached Rust `matcher::build_matcher_regex` compiled ~500k Unicode regexes on 290-file
     `template-press-rs` (41.77s user CPU). Adding a bounded 512-entry `RwLock<HashMap>` cache
     cut user CPU **12.4×** (41.77s → 3.37s) in Track A.

---

## 4. Track B (`v1-opt`) Step-by-Step Ablation

Every Track B optimization preserves `unsafe_code = "forbid"`, adds **zero new crates**, preserves
every G3/G8 no-follow/containment/TOCTOU guarantee, and was validated for 100% parity after each
step:

- **Opt 1 (`fsync` parity + sandbox `SkipSync`):** Switch `FsyncPolicy::Sync` on Unix from
  `File::sync_all()` to `rustix::fs::fsync` (exact POSIX `fsync(2)` parity with Python's
  `os.fsync()`), and pass `FsyncPolicy::SkipSync` strictly inside throwaway `OwnedSandbox`
  verification copies (real `rebrand` always keeps `FsyncPolicy::Sync`).
- **Opt 2 (Pre-compiled matchers + whole-file pre-check + lazy `keep_names` + `Cow` rewrites):**
  Compile `verifier` scan fields once per `scan()`, skip line-splitting and `kept_spans` when no
  field regex or rule literal matches the whole file, defer `RewrittenForms` construction in
  `check_keep_surfaces` until a sibling regex hits, and use zero-copy `Cow<'_, str>` in
  `rewrite_file_cow` with substring pre-filtering.
- **Opt 3 (Bounded root-pinned `DirFdCache`):** Open the canonicalized root directory once via `/`
  with `O_NOFOLLOW | O_DIRECTORY`, cache up to 96 relative subdirectory `OwnedFd`s (well below
  macOS's default 256 `RLIMIT_NOFILE`), and perform `openat`/`fstat`/`statat`/`symlinkat` pinned to
  parent directory fds (cutting per-file syscalls from ~54 to ~4 while strengthening containment).
- **Opt 4 (Profiler-guided deduplication + `d_type` + ASCII fast path):** Guided by macOS `sample`:
  (a) share one `capture_surface_snapshot` across all `[[remove]] dir` declarations in
  `plan_removals` (saved ~7s on `rs-launch-blueprint`), (b) stream `verify_cmd::preflight`
  presence checks with early exit once all required needles are observed (saved ~1.3s and cut peak
  RSS from 224 MB), (c) filter non-directories via `DirEntry::file_type()` (`d_type`) before
  `lstat` in `active_gitignore_paths`, (d) add an ASCII fast path in `rules::alias_component`
  before Unicode NFD decomposition, and (e) pass `&source_snapshot` into `build_plan_with_snapshot`.
- **Opt 5 (`std::thread::scope` parallelism + shared read-only target snapshot):** Fan out
  read/copy/scan passes across up to 8 threads in `sandbox`, `verifier::scan`, `build_plan`,
  `apply_replacements`, and `rewrite_surface_texts` with deterministic index-ordered collection,
  and share one verified target `SurfaceSnapshot` across read-only pre-sandbox steps in `verify`
  and planning steps in `rebrand`.

### Ablation Table (Median Wall-Clock Seconds)

| Workload                      | Files | Python `v5.0.0` | Track A | +Opt 1 | +Opt 2 | +Opt 3 | +Opt 4 | **+Opt 5 (Final)** | **Final Speedup** |
| ----------------------------- | ----: | --------------: | ------: | -----: | -----: | -----: | -----: | -----------------: | ----------------: |
| `verify rs-launch-blueprint`  | 9,750 |         120.93s | 139.16s | 35.92s | 33.24s | 28.07s | 16.54s |         **12.60s** |         **9.60×** |
| `verify template-press-rs`    |   290 |          13.41s |   9.54s |  6.63s |  6.10s |  6.23s |  3.41s |          **2.59s** |         **5.18×** |
| `verify py-launch-blueprint`  |   354 |           6.15s |   7.61s |  4.55s |  4.47s |  4.39s |  2.36s |          **1.54s** |         **3.99×** |
| `verify ts-launch-blueprint`  |   377 |           6.17s |   7.43s |  4.07s |  3.79s |  3.61s |  2.39s |          **1.59s** |         **3.88×** |
| `verify mcp-launch-blueprint` |    19 |           1.05s |   1.20s |  1.03s |  1.00s |  1.34s |  0.87s |          **0.60s** |         **1.75×** |
| `rebrand synthetic-100`       |   101 |           4.11s |  10.47s |  3.53s |  3.39s |  3.29s |  3.14s |          **2.51s** |         **1.64×** |
| `rebrand rust-workspace-50`   |    51 |           4.39s |   4.78s |  3.58s |  3.57s |  4.69s |  4.29s |          **2.77s** |         **1.58×** |
| `dry-run py-launch-blueprint` |   354 |           6.23s |   4.17s |  4.06s |  4.01s |  4.35s |  2.78s |          **2.02s** |         **3.08×** |

_(Note: `rs-launch-blueprint` Opt 5 median across 3 runs was 12.60s with min 12.44s / max 13.83s;
earlier single run measured 12.35s / 9.79×.)_

---

## 5. Wall-Clock Attribution (Amdahl's Law Breakdown)

Using the compiled C `git` timing shim on the final Track B binary:

| Run                                               | Total Wall | External `git` Wall (% / Spawns) | In-Process Engine Wall | Top `git` Subcommands                                                                      |
| ------------------------------------------------- | ---------: | -------------------------------: | ---------------------: | ------------------------------------------------------------------------------------------ |
| `tpress verify mcp-launch-blueprint` (19 files)   |      1.05s |      **0.59s (56.4%, 81 calls)** |                  0.46s | `config`: 32 (0.22s), `rev-parse`: 16 (0.11s), `check-ignore`: 16 (0.11s)                  |
| `tpress verify template-press-rs` (290 files)     |      3.15s |     **1.35s (42.8%, 129 calls)** |              **1.80s** | `check-ignore`: 64 (0.52s), `add`: 2 (0.26s), `config`: 32 (0.26s)                         |
| `press verify template-press-rs` (Python)         |     15.12s |         3.82s (25.2%, 408 calls) |                 11.30s | `check-ignore`: 208 (1.77s), `config`: 104 (0.86s), `rev-parse`: 52 (0.45s)                |
| `tpress verify rs-launch-blueprint` (9,750 files) |     12.75s |     **7.16s (56.2%, 249 calls)** |              **5.59s** | `add`: 2 (4.33s), `check-ignore`: 172 (1.38s), `commit`: 1 (0.52s), `ls-files`: 18 (0.45s) |

**Key takeaway:** After Track B, **43%–56% of `tpress verify` wall-clock is external `git`
itself** (`git add`/`commit` of the 9,750-file sandbox alone consumes 4.85s, plus 2.31s of
`check-ignore`/`ls-files`/`config` double-capture bracketing). Further meaningful speedups on
`verify` would require replacing external `git` subprocesses with in-process `gix` (out of scope
for v1 because `git` CLI parity is part of the security contract). For `rebrand` runs with
`[[regenerate]]` rules (e.g. `cargo update`, `uv lock`), external tool execution dominates once
the press engine itself finishes in ~1–2s.

---

## 6. CI Comparison (Self-Repo & Downstream Consumer)

### 6a. Self-Repository CI (`template-press` Python vs. `template-press-rs` Rust)

| CI Surface                   | Python `template-press` (Run `#46157820111`, Blacksmith runners) |       Rust `template-press-rs` (PR #8 Merge `#46208674917`, GitHub-hosted) | Comparison                                                   |
| ---------------------------- | ---------------------------------------------------------------: | -------------------------------------------------------------------------: | ------------------------------------------------------------ |
| **Linux test suite**         |                  141s job (`125s` pytest+cov, 4-vCPU Blacksmith) | **111s job** (`26s` default + `27s` all-features + `9s` doctests + clippy) | **4.8× faster per test pass** (standard runner)              |
| **Coverage job**             |                             Included in Ubuntu job (`125s` step) |              **78s job** (`46s` `llvm-cov` step enforcing 90/95/95 floors) | **2.7× faster** coverage run                                 |
| **macOS test suite**         |                      256s job (`241s` pytest, 6-vCPU Blacksmith) |   242s job on PR #8 _(pre-Opt 1 `F_FULLFSYNC`; drops further after PR #9)_ | Faster even before Track B, on standard runner               |
| **MSRV + Install smoke**     |                                              10s (`build-smoke`) |                                 38s (`msrv-floor`) + 51s (`install-smoke`) | Stronger consumer packaging guarantees                       |
| **Total `ci-ok` wall-clock** |                 **308s (5m 08s)** _(6m 20s–9m 13s with Windows)_ |                                **260s (4m 20s)** on PR #8 _(2m 15s on M0)_ | **−48s (−16%)** while running 2× test passes + MSRV + CodeQL |

### 6b. Downstream Consumer CI (`press-verify.yml`)

| Consumer Repository              | Files | Python `uvx` `press-verify.yml` (Measured CI)                                                              | Rust `tpress` (Local / Projected CI)                                             | Net CI Win                                    |
| -------------------------------- | ----: | ---------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- | --------------------------------------------- |
| `smorinlabs/rs-launch-blueprint` | 9,750 | **165s–229s job** (`152s–219s` verify step + ~13s `setup-uv`/install; Runs `#46200227761`, `#46180167260`) | **12.6s local** → **~18–25s CI job** (prebuilt release binary, zero Python/`uv`) | **~7–10× faster** (~2.5–3.5 min saved per PR) |
| `smorinlabs/template-press-rs`   |   290 | **29s–33s job** (`~16s` verify + ~13s `setup-uv`/install; PR #8)                                           | **2.6s local** → **~8–10s CI job**                                               | **~3× faster**                                |

---

## 7. Windows Support Recommendation

> **Update (M8 / PR #10):** Full native Windows support (`x86_64-pc-windows-msvc`, zero `unsafe`
> via `winapi-util` + `winsafe::MoveFileEx`), `windows-latest` CI coverage, and `cargo-dist`
> Windows release archives + PowerShell installer have since been implemented and merged.

**Original M7 assessment:** Defer native Windows until a concrete Windows user or consumer repo requests it;
when requested, implement it as an incremental follow-on PR (~3–5 days), keeping Windows CI
scoped to a fast targeted job.**

### Evidence & Rationale

1. **Where the Rust port already wins big:** The largest real-world payoff is **Linux & macOS
   downstream `press-verify.yml` CI** (**7–10× faster** on large repos like `rs-launch-blueprint`)
   and local macOS/Linux template stamping (**1.6–5.2× faster**). Neither GitHub Actions
   `press-verify.yml` nor current blueprint workflows run on Windows runners.
2. **Cost of adding Windows now:**
   - Core Unix-only modules (`safety.rs` `openat`/`O_NOFOLLOW`/`DirFdCache`, `inventory.rs`
     `OsStrExt`, `rename_noreplace` via `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`,
     reparse-point/junction checks, `clean_cmd.rs` case-insensitive path identity) require careful
     Windows Win32 equivalents (~3–5 days of implementation + testing to hold the same G3/G8
     security bar under `unsafe_code = "forbid"` via safe wrappers or `windows-sys`).
   - Adding a mandatory `windows-latest` matrix leg to self-repo CI increases CI wall-clock and
     runner cost (Python's historical Windows CI took **6m 20s–9m 13s**, which is why Python
     `template-press` itself demoted Windows CI to manual-only).
3. **Why adding Windows later is clean if needed:** All platform-specific filesystem primitives are
   already isolated behind `#[cfg(unix)]` boundaries in `crates/core/src/rebrand/{safety,inventory}.rs`
   and `crates/cli/src/{rebrand,verify,clean}_cmd.rs`. The pure domain engine (`identity`, `matcher`,
   `rules`, `pathing`, `keep_names`, `pipeline`, `rust_text`, `synthesize`, `ignores`,
   `verify_config`, `removal_types`) is already 100% portable Rust.

## Python 5.0.0 and Rust 6.1.0

These runs compare the two published releases, installed from PyPI. They were made on 2026-12-31 on an
Apple M4 Pro (14 cores, 64 GB) running macOS 27.2.1. Each time is the median wall-clock time, and every
run exited `0`.

| Command                              | Repository            | Files | Runs (5.0.0 / 6.1.0) | Python 5.0.0 | Rust 6.1.0 | Speedup |
| ------------------------------------ | --------------------- | ----: | -------------------: | -----------: | ---------: | ------: |
| `press verify`                       | `rs-launch-blueprint` | 9,905 |                2 / 3 |      119.32s |     11.96s |   10.0× |
| `press verify`                       | `py-launch-blueprint` |   378 |                3 / 3 |        7.19s |      1.26s |    5.7× |
| `press verify`                       | `ts-launch-blueprint` |   389 |                3 / 3 |        7.35s |      1.28s |    5.7× |
| `press rebrand --config … --dry-run` | `py-launch-blueprint` |   378 |                5 / 5 |        7.02s |      0.99s |    7.1× |
| `press --version`                    | none                  |     — |              20 / 20 |       60.9ms |      4.0ms |     15× |
