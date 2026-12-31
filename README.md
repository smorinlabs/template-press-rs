# `template-press` (`press`)

Template Press is a Rust port of [`smorinlabs/template-press`](https://github.com/smorinlabs/template-press).
The original port targeted Python 5.0.0. [The porting ledger](PORTING.md) tracks subsequent changes
and differences in verification behavior.

## Features

- **`press rebrand`** — Stamps a target Git repository from a committed `press/press-source.toml`
  (or `--accept-discovery`) toward `[answers]` in `--config ANSWERS.toml`, executing `[[reset]]`,
  content/path rewrites, `[[remove]]` (files and frozen directories), `[[edit]]`, `[[regenerate]]`,
  inline leak detection, and a post-apply private-sandbox `verify` gate before writing
  `press/press-receipt.toml`.
- **`press verify`** — Hermetic self-press leak check inside an owned, torn-down sandbox with
  deterministic SHA-256 synthetic destination identities, source-anchored `[[verify.ignore]]`,
  E8 untracked `.gitignore` near-miss hints, and machine-readable `--json` output.
- **`press clean`** — Standalone declared cleanup of exact ignored files and Git directories
  (`--show` preview supported).
- **`press check-tools`** — Verifies executables declared in `press/press-rules.toml` are
  present on `PATH`.
- **Standalone library crate (`template-press`)** — Exposes the full zero-`unsafe` rebranding,
  verification, safety, and Git surface inventory engine for embedding in Rust tooling across
  Linux, macOS, and Windows.

## Benchmarks

Full methodology, Track A (`v1-parity`) vs. Track B (`v1-opt`) ablations, `git` subprocess
attribution, CI comparisons, and Windows support analysis live in
[docs/benchmarks/python-vs-rust-report.md](docs/benchmarks/python-vs-rust-report.md).

| Workload                                      | Tracked Files | Python `v5.0.0` | Rust `press` |  Speedup |
| --------------------------------------------- | ------------: | --------------: | -----------: | -------: |
| `verify rs-launch-blueprint`                  |         9,750 |         120.93s |   **12.60s** | **9.6×** |
| `verify template-press`                       |           290 |          13.41s |    **2.59s** | **5.2×** |
| `verify py-launch-blueprint`                  |           354 |           6.15s |    **1.54s** | **4.0×** |
| `verify ts-launch-blueprint`                  |           377 |           6.17s |    **1.59s** | **3.9×** |
| `rebrand --dry-run` (`py-launch-blueprint`)   |           354 |           6.23s |    **2.02s** | **3.1×** |
| `rebrand` (101-file repo, full POSIX `fsync`) |           101 |           4.11s |    **2.51s** | **1.6×** |

## Install

Prebuilt `press` binaries support Linux and macOS on x64 and ARM64, and Windows on x64.
Linux ARM64 support starts with the first release after 6.0.2. For Linux, PyPI provides
glibc and musl wheels, npm uses static musl binaries, and GitHub Releases provide glibc archives.

- **PyPI (`uvx` / `pip`)** — no Rust toolchain required:
  ```bash
  uvx --from template-press press --help
  # or install globally
  uv tool install template-press
  # or pip
  pip install template-press
  ```
- **npm (`npx` / `npm`)** — downloads only your platform's prebuilt binary (zero postinstall scripts):
  ```bash
  npx template-press --help
  # or install globally
  npm install -g template-press
  ```
- **Cargo (`crates.io` / `cargo-binstall`)**:
  ```bash
  cargo binstall template-press-cli
  # or build from source
  cargo install --locked template-press-cli
  ```
- **Shell / PowerShell installers** (GitHub Releases):
  ```bash
  # Linux / macOS
  curl --proto '=https' --tlsv1.2 -LsSf \
    https://github.com/smorinlabs/template-press-rs/releases/latest/download/template-press-cli-installer.sh | sh
  ```
  ```powershell
  # Windows
  powershell -ExecutionPolicy Bypass -c "irm https://github.com/smorinlabs/template-press-rs/releases/latest/download/template-press-cli-installer.ps1 | iex"
  ```
- **Standalone Rust library**:
  ```bash
  cargo add template-press
  ```

> Looking for the legacy Python implementation? Install `template-press<6` and invoke `tpress` (from [`smorinlabs/template-press`](https://github.com/smorinlabs/template-press)); both coexist side by side on `PATH`.

## Quick start

```bash
# Verify a template repository (hermetic sandbox self-press)
press verify --target /path/to/repo --json

# Dry-run a rebrand
press rebrand --target /path/to/repo --config answers.toml --dry-run

# Or build directly from a local checkout
cargo build --release --locked --bin press
./target/release/press verify --target /path/to/repo --json
```

## Rebranding generated clients

If your template tracks `baml_client/inlinedbaml.py` or `baml_client/inlinedbaml.ts`, declare how
to rebuild or remove it in `press/press-rules.toml`. Review the command before running
`press rebrand`. A directory rule replaces the whole directory, including ignored files inside it.
Keep hand-written code outside that directory.

For a Python client generated inside the package, this rule follows the package through successive
renames. It also rewrites a display name such as `Acme Widget` inside `AcmeWidgetConfig`.

```toml
[rules]
substring_rewrite_fields = ["display_name_pascal"]

[[regenerate]]
dir = "src/{package_name}/baml_client"
command = ["uv", "run", "--offline", "baml-cli", "generate"]
verify_exempt = true
reason = "BAML client rebuilt from baml_src"
```

`press verify` lists the exemption and never runs the generator. A real rebrand checks for dirty
or untracked work before removing stale output. It scans every regenerated file for the old
identity and records the source and destination directories in the receipt. The command must
create the declared directory. A failed command or scan leaves no success receipt.

For Cargo projects, `press` consults offline Cargo metadata when available and falls back to
manifest rules. It refuses renames that break implicit entry points or create two source paths
for the same target. Declare an explicit target path in `Cargo.toml` to resolve an ambiguity.

## Workspace layout

- `Cargo.toml` / `src/` — standalone `[lib]`-only Rust library crate (`template-press`)
- `crates/core/` — zero-`unsafe` rebrand, verification, safety (`rustix` on Unix, `winapi-util` + `winsafe` on Windows), and Git inventory engine
- `crates/cli/` — `press` CLI binary and integration/acceptance suites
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
