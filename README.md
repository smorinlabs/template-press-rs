# `template-press-rs` (`tpress`)

A zero-`unsafe` Rust port of [`smorinlabs/template-press`](https://github.com/smorinlabs/template-press)
(`v5.0.0`) delivering byte-for-byte behavioral parity with up to **9.6× faster `verify`** and
**3.1× faster `--dry-run`** on large repositories.

## Features

- **`tpress rebrand`** — Stamps a target Git repository from a committed `press/press-source.toml`
  (or `--accept-discovery`) toward `[answers]` in `--config ANSWERS.toml`, executing `[[reset]]`,
  content/path rewrites, `[[remove]]` (files and frozen directories), `[[edit]]`, `[[regenerate]]`,
  inline leak detection, and a post-apply private-sandbox `verify` gate before writing
  `press/press-receipt.toml`.
- **`tpress verify`** — Hermetic self-press leak check inside an owned, torn-down sandbox with
  deterministic SHA-256 synthetic destination identities, source-anchored `[[verify.ignore]]`,
  E8 untracked `.gitignore` near-miss hints, and machine-readable `--json` output.
- **`tpress clean`** — Standalone declared cleanup of exact ignored files and Git directories
  (`--show` preview supported).
- **`tpress check-tools`** — Verifies executables declared in `press/press-rules.toml` are
  present on `PATH`.
- **Standalone library crate (`template-press-rs`)** — Exposes the full zero-`unsafe` rebranding,
  verification, safety, and Git surface inventory engine for embedding in Rust tooling across
  Linux, macOS, and Windows.

## Benchmarks

Full methodology, Track A (`v1-parity`) vs. Track B (`v1-opt`) ablations, `git` subprocess
attribution, CI comparisons, and Windows support analysis live in
[docs/benchmarks/python-vs-rust-report.md](docs/benchmarks/python-vs-rust-report.md).

| Workload                                      | Tracked Files | Python `v5.0.0` | Rust `tpress` |  Speedup |
| --------------------------------------------- | ------------: | --------------: | ------------: | -------: |
| `verify rs-launch-blueprint`                  |         9,750 |         120.93s |    **12.60s** | **9.6×** |
| `verify template-press-rs`                    |           290 |          13.41s |     **2.59s** | **5.2×** |
| `verify py-launch-blueprint`                  |           354 |           6.15s |     **1.54s** | **4.0×** |
| `verify ts-launch-blueprint`                  |           377 |           6.17s |     **1.59s** | **3.9×** |
| `rebrand --dry-run` (`py-launch-blueprint`)   |           354 |           6.23s |     **2.02s** | **3.1×** |
| `rebrand` (101-file repo, full POSIX `fsync`) |           101 |           4.11s |     **2.51s** | **1.6×** |

## Quick start

```bash
# Build the release binary
cargo build --release --locked --bin tpress

# Verify a repository (side-by-side with Python `press`)
./target/release/tpress verify --target /path/to/repo --json

# Dry-run a rebrand
./target/release/tpress rebrand --target /path/to/repo --config answers.toml --dry-run
```

## Workspace layout

- `Cargo.toml` / `src/` — standalone `[lib]`-only Rust library crate (`template-press-rs`)
- `crates/core/` — zero-`unsafe` rebrand, verification, safety (`rustix` on Unix, `winapi-util` + `winsafe` on Windows), and Git inventory engine
- `crates/cli/` — `tpress` CLI binary and integration/acceptance suites
- `PORTING.md` — Python-to-Rust API/test traceability ledger and verification log
- `docs/benchmarks/` — baseline metrics and Python-vs-Rust benchmark report

## Common development commands

```bash
just --list           # list all available task recipes
just format           # format Rust and non-Rust files
just check            # run all read-only quality, lint, security, and test gates
just coverage         # run llvm-cov and enforce 90/95/95 workspace floors
just lib-check        # verify packed standalone library consumption (default + minimal features)
just check-packaging  # verify packed `.crate` contents and metadata
```

## License

Dual-licensed under MIT or Apache-2.0. See [LICENSE](LICENSE) and [LICENSE-MIT](LICENSE-MIT).
