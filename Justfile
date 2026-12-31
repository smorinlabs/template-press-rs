# template-press Level 2 task runner (R42, R27–R35, R37–R41, R50, R02, py P11, Blaze §3.3).
# Level 1 base-toolchain bootstrap (`rustup` + `just`) lives in `Makefile`.
# Every tool invocation follows R42: `cargo <sub>` for `cargo-<sub>` executables
# (including rustup components `rustfmt` and `clippy`), bare `<tool>` on PATH
# otherwise, with no provisioner prefix and no Cargo aliases.

package_name := "template-press"
app_name := "press"

# Single authoritative declared dev-tool table (R42).
# Format: <executable>:<install-tool spec>
# `check-deps` and `setup` read this list directly. mise.toml and .flox/env/manifest.toml repeat it
# for people who use mise or Flox, and `just check-tool-drift` fails when they differ (ADR 0002).
cargo_binstall_version := "1.23.0"
ubi_cli_version := "0.12.0"
lefthook_version := "2.1.14"
committed_version := "1.1.11"
contributors_runner := "npx --yes contributors-please@1.4.3"
rustup_components := "rustfmt clippy llvm-tools-preview"
cargo_tools := "cargo-deny:cargo-deny@0.20.2 cargo-audit:cargo-audit@0.22.2 cargo-nextest:cargo-nextest@0.9.146 cargo-insta:cargo-insta@1.48.0 cargo-llvm-cov:cargo-llvm-cov@0.9.1 dprint:dprint@0.57.4 ast-grep:ast-grep@0.45.3 committed:committed@1.1.11 typos:typos-cli@1.50.3 ryl:ryl@0.22.0 mdbook:mdbook@0.5.4"
ubi_tools := "lefthook:ubi:evilmartians/lefthook@v2.1.14 gitleaks:ubi:gitleaks/gitleaks@v8.30.1 editorconfig-checker:ubi:editorconfig-checker/editorconfig-checker@v4.0.2 actionlint:ubi:rhysd/actionlint@v1.7.12 zizmor:ubi:zizmorcore/zizmor@v1.30.1 lychee:ubi:lycheeverse/lychee@lychee-v0.24.2"

# Coverage floors (LLVM metrics). The ONLY place the threshold values live (R35).
coverage_fail_under := "--fail-under-lines 95 --fail-under-functions 95 --fail-under-regions 90"

# `just debug-info` warns when `target/debug` is larger than this. A clean `just check` leaves about
# 2,800 MiB, so a larger folder holds output from older versions.
debug_size_limit_mib := "4096"

# List all available recipes
[group('help')]
@default:
    just --list --unsorted

# ================================
# SETUP & TOOLCHAIN (R42, R37)
# ================================

# Check whether required dev tools and rustup components are installed
[group('setup'), group('debug')]
check-deps:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    missing=0
    for cmd in rustup cargo just; do
        if ! command -v "$cmd" >/dev/null 2>&1; then
            printf 'MISSING %s -> RUN make bootstrap\n' "$cmd"
            missing=$((missing + 1))
        fi
    done
    if command -v rustup >/dev/null 2>&1; then
        installed_components=$(rustup component list --installed)
        for comp in {{rustup_components}}; do
            prefix="${comp%-preview}"
            if ! grep -q "^${prefix}-" <<<"$installed_components"; then
                printf 'MISSING %s -> RUN rustup component add %s\n' "$comp" "$comp"
                missing=$((missing + 1))
            fi
        done
    fi
    for entry in {{cargo_tools}} {{ubi_tools}}; do
        tool="${entry%%:*}"
        spec="${entry#*:}"
        if ! command -v "$tool" >/dev/null 2>&1; then
            printf 'MISSING %s -> RUN just install-tool %s\n' "$tool" "$spec"
            missing=$((missing + 1))
        fi
    done
    if command -v lefthook >/dev/null 2>&1; then
        got_lh=$(lefthook version 2>/dev/null || true)
        if ! bash scripts/lefthook-is-current.sh "{{lefthook_version}}"; then
            printf 'TOO OLD lefthook (got %s, need %s or newer) -> RUN just install-tool ubi:evilmartians/lefthook@v%s\n' "$got_lh" "{{lefthook_version}}" "{{lefthook_version}}"
            missing=$((missing + 1))
        fi
    fi
    if command -v committed >/dev/null 2>&1; then
        got_cm=$(committed --version 2>/dev/null | awk '{print $2}' || true)
        if [ "$got_cm" != "{{committed_version}}" ]; then
            printf 'PIN MISMATCH committed (got %s, want %s) -> RUN just install-tool committed@%s\n' "$got_cm" "{{committed_version}}" "{{committed_version}}"
            missing=$((missing + 1))
        fi
    fi
    if ! command -v shellcheck >/dev/null 2>&1; then
        printf 'MISSING shellcheck -> RUN bash scripts/install-shellcheck.sh\n'
        missing=$((missing + 1))
    fi
    if [ "$missing" -ne 0 ]; then
        exit 1
    fi
    echo "All required tools and rustup components are installed."

alias c := check-deps

# Install a pinned dev tool from crates.io via cargo-binstall (R42) or ubi:<project>@<version>
[group('setup'), group('install')]
install-tool spec:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    spec="{{spec}}"
    case "$spec" in
        ubi:*)
            if ! command -v ubi >/dev/null 2>&1; then
                just install-tool "ubi-cli@{{ubi_cli_version}}"
            fi
            rest="${spec#ubi:}"
            project="${rest%@*}"
            version="${rest#*@}"
            mkdir -p "${HOME}/.local/bin"
            ubi --project "$project" --tag "$version" --in "${HOME}/.local/bin"
            ;;
        *)
            if ! command -v cargo-binstall >/dev/null 2>&1; then
                echo "Installing cargo-binstall@{{cargo_binstall_version}}..."
                cargo install --locked cargo-binstall --version "{{cargo_binstall_version}}"
            fi
            cargo binstall --locked --no-confirm "$spec"
            ;;
    esac

# Assert that lefthook is the pinned version or newer before writing any git hook (R37)
_lefthook-minimum:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    if ! bash scripts/lefthook-is-current.sh "{{lefthook_version}}"; then
        echo "lefthook {{lefthook_version}} or newer required; run: just install-tool ubi:evilmartians/lefthook@v{{lefthook_version}}" >&2
        exit 1
    fi

# Re-wire git hooks via lefthook and set the Conventional Commits template (F145, F159, R37)
[group('setup')]
hooks-install: _lefthook-minimum
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    lefthook install
    if [ -f .gitmessage ]; then
        git config commit.template .gitmessage
    fi

# Run the pre-commit hook suite over the whole tree without wiring hooks (F175, R37)
[group('dev'), group('test')]
hooks-run:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    lefthook run pre-commit --all-files --no-auto-install

# Report-only hook-toolchain readiness doctor (F186, R37)
[group('setup'), group('debug')]
hook-check:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v make >/dev/null 2>&1; then
        make --no-print-directory hook-check
    else
        export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
        for tool in lefthook dprint ast-grep committed gitleaks editorconfig-checker ryl typos actionlint shellcheck; do
            if command -v "$tool" >/dev/null 2>&1; then
                printf '[ok] %s\n' "$tool"
            else
                printf '[missing] %s\n' "$tool"
            fi
        done
    fi

# Level 2 project setup — verify base toolchain, install pinned dev tools, and wire git hooks
[group('setup'), group('quick start')]
setup:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v make >/dev/null 2>&1; then
        make --no-print-directory check
    else
        for cmd in rustup cargo just; do
            if ! command -v "$cmd" >/dev/null 2>&1; then
                echo "error: $cmd not found — run \`make bootstrap\` first." >&2
                exit 1
            fi
        done
    fi
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    echo "[1/4] Activating pinned toolchain from rust-toolchain.toml..."
    rustc --version
    echo "[2/4] Installing declared crates.io and release dev tools..."
    for entry in {{cargo_tools}} {{ubi_tools}}; do
        tool="${entry%%:*}"
        spec="${entry#*:}"
        need_install=0
        if ! command -v "$tool" >/dev/null 2>&1; then
            need_install=1
        elif [ "$tool" = "lefthook" ] && ! bash scripts/lefthook-is-current.sh "{{lefthook_version}}"; then
            need_install=1
        elif [ "$tool" = "committed" ] && [ "$(committed --version 2>/dev/null | awk '{print $2}' || true)" != "{{committed_version}}" ]; then
            need_install=1
        fi
        if [ "$need_install" -eq 1 ]; then
            just install-tool "$spec"
        fi
    done
    if ! command -v shellcheck >/dev/null 2>&1; then
        echo "Installing ShellCheck..."
        bash scripts/install-shellcheck.sh
    fi
    echo "[3/4] Installing git hooks and commit template..."
    if [ -f PROJECTS.md ] && [ ! -d projects ]; then
        mkdir -p projects
        : > projects/.gitkeep
    fi
    just hooks-install
    echo "[4/4] Verifying tool inventory..."
    just check-deps
    echo "Setup complete. Run \`just check\` to verify the workspace."

# ================================
# FORMAT, LINT, TYPECHECK, SECURITY & TEST
# ================================

# Format every Rust and non-code file in the repository in place (R27, R29)
[group('dev')]
format:
    cargo fmt --all
    dprint fmt

alias f := format

# Format non-Rust files (TOML, YAML, JSON/JSONC, Markdown) with dprint (R29)
[group('dev')]
format-files:
    dprint fmt

# Check Rust formatting without writing; also fail on ignored rustfmt.toml keys or unreached tracked .rs files (R27)
[group('dev')]
format-check:
    #!/usr/bin/env bash
    set -euo pipefail
    rc=0
    out=$(cargo fmt --all -- --check --verbose 2>&1) || rc=$?
    grep -v -e '^Formatting ' -e '^Using rustfmt config file ' -e '^Spent ' <<<"$out" || true
    if [ "$rc" -ne 0 ]; then
        exit "$rc"
    fi
    if grep -q "can't set" <<<"$out"; then
        echo "error: rustfmt.toml sets a key this toolchain ignores" >&2
        exit 1
    fi
    root=$(pwd -P)
    # Exclude archived P01/P02 research fixtures under research/ (stripped in stamped child repos).
    unreached=$(LC_ALL=C comm -23 \
        <(git ls-files -- '*.rs' ':!research/' | LC_ALL=C sort) \
        <(sed -n "s|^Formatting $root/||p" <<<"$out" | LC_ALL=C sort -u))
    if [ -n "$unreached" ]; then
        printf 'error: tracked .rs files that cargo fmt does not reach:\n%s\n' "$unreached" >&2
        exit 1
    fi

# Check Rust formatting (shorthand alias recipe for format-check)
[group('dev')]
@fmt: format-check

# Check non-Rust file formatting with dprint (R29)
[group('dev')]
check-files:
    dprint check

# Run ast-grep security rule self-tests and full-tree scan with zero-file / zero-rule guards (R31)
[group('dev')]
security:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    ast-grep test --skip-snapshot-tests
    summary=$(ast-grep scan --error --inspect summary 2>&1 >/dev/null) || { ast-grep scan --error; exit 1; }
    files=$(printf '%s\n' "$summary" | sed -n 's/.*scannedFileCount=\([0-9]*\).*/\1/p')
    rules=$(printf '%s\n' "$summary" | sed -n 's/.*effectiveRuleCount=\([0-9]*\).*/\1/p')
    if [ "${files:-0}" -eq 0 ]; then echo "security: scanned 0 files" >&2; exit 1; fi
    if [ "${rules:-0}" -eq 0 ]; then echo "security: loaded 0 rules" >&2; exit 1; fi
    echo "security: ${files} files, ${rules} rules, 0 findings"

# Run auxiliary non-compiling hygiene gates: editorconfig, YAML lint, spell check, workflow lint (R40)
[group('dev')]
check-hygiene:
    editorconfig-checker
    ryl .
    typos
    actionlint

# Check blobs against the 1 MiB large-file guard (R14; defaults to origin/main..HEAD + staged)
[group('dev')]
[positional-arguments]
check-large-files *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "$#" -gt 0 ]; then
        exec sh scripts/check-large-files.sh "$@"
    fi
    base=""
    for candidate in origin/main refs/remotes/origin/HEAD; do
        if git rev-parse --verify --quiet "${candidate}^{commit}" >/dev/null 2>&1; then
            base="${candidate}"
            break
        fi
    done
    if [ -z "${base}" ]; then
        echo "[check-large-files] ERROR: origin/main (and origin/HEAD) not found; fetch origin/main or pass --staged / --range <base> <head>." >&2
        exit 1
    fi
    rc=0
    ahead=$(git rev-list --count "${base}..HEAD")
    if [ "${ahead}" -gt 0 ]; then
        sh scripts/check-large-files.sh --range "${base}" HEAD || rc=$?
    fi
    sh scripts/check-large-files.sh --staged || rc=$?
    exit "$rc"

# Build the Rust press CLI and run press verify against checked-out .blueprints/* targets if present
[group('dev')]
press-verify:
    #!/usr/bin/env bash
    set -euo pipefail
    target_dir=$(cargo metadata --no-deps --format-version 1 --offline --locked \
        | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
    press_bin="${target_dir}/debug/{{app_name}}"
    cargo build --locked -p template-press-cli --bin {{app_name}}
    "${press_bin}" --version
    ran=0
    for target in py-launch-blueprint ts-launch-blueprint rs-launch-blueprint; do
        if [ -d ".blueprints/${target}" ]; then
            "${press_bin}" verify --target ".blueprints/${target}"
            ran=1
        fi
    done
    if [ "$ran" -eq 0 ]; then
        echo "[press-verify] NOTE: .blueprints/* not checked out locally; built {{app_name}} CLI (full cross-repo verify runs in press-verify.yml)."
    fi

# Scan staged changes and commits ahead of origin/main for secrets with gitleaks (R39)
[group('dev')]
[positional-arguments]
check-gitleaks *args:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    base="${1:-origin/main}"
    if ! command -v gitleaks >/dev/null 2>&1; then
        echo "gitleaks not found on PATH — install with: just install-tool ubi:gitleaks/gitleaks@v8.30.1" >&2
        exit 1
    fi
    gitleaks git --pre-commit --staged --no-banner --redact --config .gitleaks.toml .
    if git rev-parse --verify --quiet "${base}^{commit}" >/dev/null 2>&1; then
        ahead=$(git rev-list --count "${base}..HEAD")
        if [ "${ahead}" -gt 0 ]; then
            gitleaks git --no-banner --redact --config .gitleaks.toml --log-opts="${base}..HEAD" .
        fi
    fi

# Lint Conventional Commits ahead of origin/main via committed (skips cleanly when ahead == 0) (R38)
[group('dev')]
[positional-arguments]
check-committed *args:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    base="${1:-origin/main}"
    if ! git rev-parse --verify --quiet "${base}^{commit}" >/dev/null 2>&1; then
        echo "[check-committed] SKIP: base ref '${base}' not found."
        exit 0
    fi
    ahead=$(git rev-list --count "${base}..HEAD")
    if [ "${ahead}" -eq 0 ]; then
        echo "[check-committed] SKIP: 0 commits ahead of ${base}."
        exit 0
    fi
    if ! command -v committed >/dev/null 2>&1; then
        echo "committed {{committed_version}} not found on PATH — install with: just install-tool committed@{{committed_version}}" >&2
        exit 1
    fi
    committed -vv --no-merge-commit "${base}..HEAD"

# Verify declared MSRV floor from Cargo.toml compiles across workspace targets (R11, F033)
[group('dev')]
msrv-check:
    #!/usr/bin/env bash
    set -euo pipefail
    msrv=$(sed -n 's/^rust-version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n 1)
    if [ -z "$msrv" ]; then
        echo "error: rust-version not found in Cargo.toml" >&2
        exit 1
    fi
    if ! command -v rustup >/dev/null 2>&1; then
        echo "rustup not found on PATH — run: make bootstrap" >&2
        exit 1
    fi
    if ! rustup toolchain list | grep -qE "^${msrv}([.-]|$)"; then
        echo "MSRV toolchain ${msrv} not installed — run: rustup toolchain install ${msrv} --profile minimal --no-self-update" >&2
        exit 1
    fi
    RUSTUP_TOOLCHAIN="$msrv" cargo check --locked --workspace --all-targets
    RUSTUP_TOOLCHAIN="$msrv" cargo check --locked --workspace --all-targets --all-features

# Check published library crates for SemVer breaks across all features (R04, OV-18)
[group('dev'), group('releases')]
[positional-arguments]
semver-check *args:
    #!/usr/bin/env bash
    set -euo pipefail
    base="${1:-}"
    if [ -z "$base" ]; then
        merged_tags=$(git tag --list 'v*' --sort=-version:refname --merged HEAD)
        while IFS= read -r tag; do
            [ -n "${tag}" ] || continue
            if git cat-file -e "${tag}:Cargo.toml" 2>/dev/null \
                && git cat-file -e "${tag}:crates/core/Cargo.toml" 2>/dev/null \
                && git cat-file -e "${tag}:src/lib.rs" 2>/dev/null; then
                base="${tag}"
                break
            fi
        done <<<"${merged_tags}"
    fi
    if [ -z "$base" ]; then
        all_local_tags=$(git tag --list 'v*')
        if [ -z "${all_local_tags}" ] && git ls-remote --exit-code --tags origin 'refs/tags/v*' >/dev/null 2>&1; then
            echo "[semver-check] FAIL: origin has v* tags but none are fetched locally; run: git fetch --tags" >&2
            exit 1
        fi
        echo "[semver-check] SKIP: no prior Rust release tag found."
        exit 0
    fi
    for pkg in template-press-core template-press; do
        cargo semver-checks check-release -p "$pkg" --all-features --baseline-rev "$base"
    done

# Check Cargo.lock freshness across every workspace root (R41)
[group('dev')]
check-lockfile:
    bash scripts/check-cargo-lock.sh --all

# Run Clippy check-only across workspace targets (default, --no-default-features library crates, and --all-features) (R28, OV-18)
[group('dev')]
lint:
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo clippy -p template-press-core --no-default-features --locked -- -D warnings
    cargo clippy -p template-press --no-default-features --locked -- -D warnings
    cargo clippy --workspace --all-targets --locked --all-features -- -D warnings

alias l := lint

# Run Clippy check-only across workspace targets with all features (cross-OS CI leg; Windows-shell compatible)
[group('dev')]
lint-all-features:
    cargo clippy --workspace --all-targets --locked --all-features -- -D warnings

# Apply machine-applicable Clippy fixes on a clean working tree (opt-in, R28)
[group('dev')]
lint-fix:
    cargo clippy --fix --workspace --all-targets

# Quick check while editing: Clippy and nextest once, with default features (`just check` stays the full gate)
[group('dev'), group('quick start')]
check-fast:
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo nextest run --locked --workspace

# Build with a Cargo profile: dev, debugging, profiling, release, or dist (e.g. `just build debugging`)
[group('build'), group('dev')]
[positional-arguments]
build profile="dev" *args:
    cargo build --locked --profile "$@"

# Remove this workspace's own build output and the check folders; everyday third-party packages stay
[group('build'), group('dev')]
clean:
    python3 scripts/clean_target.py workspace

# Remove all build output, including compiled third-party packages
[group('build')]
clean-all:
    python3 scripts/clean_target.py all

# Fill a new worktree's empty cache with the third-party packages compiled in another checkout
[group('build'), group('dev')]
[positional-arguments]
seed-target checkout:
    python3 -B scripts/seed_target.py "$1"

# Type-check every target in default, --no-default-features library, and --all-features configurations; warnings fail (R30, OV-18)
[group('dev')]
typecheck:
    CARGO_BUILD_WARNINGS=deny cargo check --workspace --all-targets --locked --keep-going
    CARGO_BUILD_WARNINGS=deny cargo check -p template-press-core --no-default-features --locked --keep-going
    CARGO_BUILD_WARNINGS=deny cargo check -p template-press --no-default-features --locked --keep-going
    CARGO_BUILD_WARNINGS=deny cargo check --workspace --all-targets --all-features --locked --keep-going

alias tc := typecheck

# Type-check all workspace targets with all features (Windows-shell compatible; relies on CARGO_BUILD_WARNINGS=deny)
[group('dev')]
ci-typecheck:
    cargo check --workspace --all-targets --all-features --locked --keep-going

# Run workspace unit, integration, and doc tests with cargo-nextest (R32 rev 3; covers default, minimal library, and all-features; runs repo contracts once)
[group('test'), group('dev')]
test *options:
    cargo nextest run --locked --profile ci-code --no-tests=pass --workspace {{options}}
    cargo nextest run --locked --workspace --all-features {{options}}
    cargo test --doc --locked -p template-press-core --no-default-features
    cargo test --doc --locked -p template-press --no-default-features
    cargo test --doc --locked --workspace
    cargo test --doc --locked --workspace --all-features

alias t := test

# Run diff-scoped selective tests for changed crates or repo contracts (fast inner loop; pass [base] or --dry-run/--list-packages/--json)
[group('test'), group('dev'), group('quick start')]
[positional-arguments]
test-changed *args:
    python3 -B scripts/test_changed.py "$@"

# Run outer-loop pre-push regression gate: single-pass workspace tests + doctests (live tests excluded)
[group('test'), group('dev')]
test-prepush:
    cargo nextest run --locked --workspace
    cargo test --doc --locked --workspace

# Code-surface test targets (excludes the 9 feature-invariant repo-contract binaries so
# cross-OS legs and the default-feature pass avoid compiling and linking skipped binaries).
code_test_targets := "--lib --bins --test config_and_secrets_contract --test error_contract --test http_adapter_boundary --test ports_contract --test properties --test acceptance --test cli --test contracts --test help_snapshots --test press_cli --test telemetry_contract"

# Run CI nextest suites across default code and all-features workspace including 1x repo contracts (ubuntu-latest)
[group('test')]
test-ci:
    cargo nextest run --locked --profile ci-code -p template-press -p template-press-core -p template-press-cli {{code_test_targets}}
    cargo nextest run --locked --profile ci --workspace --all-features

# Run cross-OS CI nextest code suite across workspace with all features (Windows-shell compatible)
[group('test')]
test-ci-os:
    cargo nextest run --locked --profile ci-code --workspace --all-features {{code_test_targets}}

# Run workspace doc tests across minimal, default, and all features (Windows-shell compatible)
[group('test')]
test-docs:
    cargo test --doc --locked -p template-press-core --no-default-features
    cargo test --doc --locked -p template-press --no-default-features
    cargo test --doc --locked --workspace
    cargo test --doc --locked --workspace --all-features

# Run workspace doc tests with all features (cross-OS CI leg; Windows-shell compatible)
[group('test')]
test-docs-all-features:
    cargo test --doc --locked --workspace --all-features

# Run ignored slow tests only (R32 M5)
[group('test')]
test-slow:
    cargo nextest run --locked --workspace --run-ignored only -E 'test(/(^|::)slow::/)'

# Run ignored live tests only (R32 M5)
[group('test')]
test-live:
    cargo nextest run --locked --workspace --run-ignored only -E 'test(/(^|::)live::/)'

# Run all workspace tests including slow, live, and doc tests (R32 rev 3)
[group('test')]
test-all:
    cargo nextest run --locked --workspace --all-features --run-ignored all
    cargo test --doc --locked --workspace --all-features

# One instrumented run, three reports, gate last so the reports exist when it fails (R35).
# Every report line carries --workspace: without it, report measures the root package only.
# NEXTEST_PROFILE=ci-code runs code tests in parallel via nextest (skipping feature-invariant
# repo-contract subprocess tests that add 0 lines of src/ coverage).
[group('test'), group('dev')]
coverage:
    cargo llvm-cov clean --workspace
    NEXTEST_PROFILE=ci-code cargo llvm-cov nextest --no-report --locked --workspace --all-features
    cargo llvm-cov report --workspace --html
    cargo llvm-cov report --workspace --lcov --output-path "${CARGO_TARGET_DIR:-target}/llvm-cov/lcov.info"
    cargo llvm-cov report --workspace --show-missing-lines {{coverage_fail_under}}

# Pack standalone library .crate archives, extract outside the repo, and verify downstream consumption (OV-18)
[group('build'), group('releases'), group('test')]
lib-check:
    #!/usr/bin/env bash
    set -euo pipefail
    meta=$(cargo metadata --no-deps --format-version 1 --offline --locked)
    ver=$(python3 -c 'import json,sys; m=json.load(sys.stdin); print(next(p["version"] for p in m["packages"] if p["name"]=="template-press"))' <<<"$meta")
    target_dir=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<<"$meta")
    scratch=$(mktemp -d)
    trap 'rm -rf "$scratch"' EXIT

    cargo fetch --locked --offline --quiet 2>/dev/null || cargo fetch --locked --quiet
    cargo package -p template-press-core -p template-press --locked --allow-dirty --no-verify --offline
    for pkg in template-press-core template-press; do
        archive="${target_dir}/package/${pkg}-${ver}.crate"
        test -f "$archive"
        tar -xzf "$archive" -C "$scratch"
    done

    # 1. Downstream consumer with default features (http + config)
    mkdir -p "${scratch}/consumer-default/src"
    cp Cargo.lock "${scratch}/consumer-default/Cargo.lock"
    cat > "${scratch}/consumer-default/Cargo.toml" <<EOF
    [package]
    name = "downstream-default"
    version = "0.1.0"
    edition = "2024"

    [dependencies]
    template-press = "${ver}"

    [patch.crates-io]
    template-press-core = { path = "${scratch}/template-press-core-${ver}" }
    template-press = { path = "${scratch}/template-press-${ver}" }
    EOF
    cat > "${scratch}/consumer-default/src/main.rs" <<'EOF'
    use template_press::{
        CreateProjectInput, HttpProjectsPort, Paths, ProjectQuery, Token, in_memory_service,
        workspace_info,
    };

    fn main() {
        let info = workspace_info();
        assert_eq!(info.version, template_press::VERSION);
        let svc = in_memory_service([]);
        let created = svc
            .create_project(&CreateProjectInput {
                name: "smoke".to_owned(),
                workspace: None,
            })
            .expect("create project");
        assert_eq!(svc.list_projects(&ProjectQuery::default()).unwrap().len(), 1);
        svc.delete_project(&created.id).expect("delete project");
        let _port = HttpProjectsPort::new("http://127.0.0.1:1", Token::new("tok"));
        let _paths = Paths::from_roots(
            "/tmp/c".into(),
            "/tmp/d".into(),
            "/tmp/s".into(),
            "/tmp/k".into(),
        );
    }
    EOF
    cargo run --offline --manifest-path "${scratch}/consumer-default/Cargo.toml" --target-dir "${target_dir}/lib-check"

    # 2. Downstream consumer with default-features = false (minimal core + traits)
    mkdir -p "${scratch}/consumer-minimal/src"
    cp Cargo.lock "${scratch}/consumer-minimal/Cargo.lock"
    cat > "${scratch}/consumer-minimal/Cargo.toml" <<EOF
    [package]
    name = "downstream-minimal"
    version = "0.1.0"
    edition = "2024"

    [dependencies]
    template-press = { version = "${ver}", default-features = false }

    [patch.crates-io]
    template-press-core = { path = "${scratch}/template-press-core-${ver}" }
    template-press = { path = "${scratch}/template-press-${ver}" }
    EOF
    cat > "${scratch}/consumer-minimal/src/main.rs" <<'EOF'
    use template_press::{CreateProjectInput, ErrorCode, ProjectQuery, in_memory_service};

    fn main() {
        let svc = in_memory_service([]);
        let created = svc
            .create_project(&CreateProjectInput {
                name: "minimal".to_owned(),
                workspace: None,
            })
            .expect("create project");
        assert_eq!(svc.get_project(&created.id).unwrap().name, "minimal");
        assert_eq!(
            svc.get_project("missing").unwrap_err().error_code(),
            ErrorCode::NotFound
        );
        assert_eq!(svc.list_projects(&ProjectQuery::default()).unwrap().len(), 1);
    }
    EOF
    cargo run --offline --manifest-path "${scratch}/consumer-minimal/Cargo.toml" --target-dir "${target_dir}/lib-check"
    tree=$(cargo tree --offline --manifest-path "${scratch}/consumer-minimal/Cargo.toml" --edges normal --prefix none)
    for forbidden in "ureq " "toml " "toml_edit " "etcetera " "clap " "axum " "tokio " "arboard "; do
        if grep -q "$forbidden" <<<"$tree"; then
            echo "lib-check: minimal consumer pulled forbidden crate '${forbidden}'" >&2
            exit 1
        fi
    done

    # 3. Private module visibility boundary check (must fail to compile)
    cat > "${scratch}/consumer-minimal/src/main.rs" <<'EOF'
    use template_press::internal::InternalMarker;
    fn main() {
        let _ = InternalMarker;
    }
    EOF
    if cargo check --offline --manifest-path "${scratch}/consumer-minimal/Cargo.toml" --target-dir "${target_dir}/lib-check" >/dev/null 2>&1; then
        echo "lib-check: private module template_press::internal unexpectedly compiled" >&2
        exit 1
    fi
    echo "lib-check passed: default + minimal consumers and private-module boundary verified (v${ver})"

# Package publishable .crate archives, extract outside the repo, install CLI into a throwaway root, and verify --version (R50, OV-18)
[group('build'), group('releases')]
install-check:
    #!/usr/bin/env bash
    set -euo pipefail
    meta=$(cargo metadata --no-deps --format-version 1 --offline --locked)
    ver=$(python3 -c 'import json,sys; m=json.load(sys.stdin); print(next(p["version"] for p in m["packages"] if p["name"]=="template-press"))' <<<"$meta")
    target_dir=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<<"$meta")
    scratch=$(mktemp -d)
    trap 'rm -rf "$scratch"' EXIT

    cargo fetch --locked --offline --quiet 2>/dev/null || cargo fetch --locked --quiet
    cargo package -p template-press-core -p template-press -p template-press-cli --locked --no-verify --offline
    for pkg in template-press-core template-press template-press-cli; do
        archive="${target_dir}/package/${pkg}-${ver}.crate"
        test -f "$archive"
        tar -xzf "$archive" -C "$scratch"
    done

    cat > "${scratch}/patch.toml" <<EOF
    [patch.crates-io]
    template-press-core = { path = "${scratch}/template-press-core-${ver}" }
    template-press = { path = "${scratch}/template-press-${ver}" }
    EOF

    cargo install \
        --path "${scratch}/template-press-cli-${ver}" \
        --root "${scratch}/root" \
        --locked \
        --offline \
        --debug \
        --no-track \
        --target-dir "${target_dir}/install-check" \
        --config "${scratch}/patch.toml"

    test -x "${scratch}/root/bin/{{app_name}}"
    got=$("${scratch}/root/bin/{{app_name}}" --version)
    want="{{app_name}} ${ver}"
    if [ "$got" != "$want" ]; then
        echo "install-check: expected '${want}', got '${got}'" >&2
        exit 1
    fi
    echo "install-check (default) passed: ${got}"

# Smoke-test PyPI maturin wheel and npm wrapper layout (R50)
[group('build'), group('releases')]
install-smoke-wrappers:
    #!/usr/bin/env bash
    set -euo pipefail
    ver=$(python3 -c 'import tomllib; print(tomllib.load(open("crates/cli/Cargo.toml", "rb"))["package"]["version"])')
    tmpdir=$(mktemp -d)
    trap 'rm -rf "$tmpdir"' EXIT
    uvx --from 'maturin>=1.7,<2.0' maturin build --locked --out "${tmpdir}/wheels"
    shopt -s nullglob
    whls=("${tmpdir}"/wheels/*.whl)
    test "${#whls[@]}" -eq 1
    whl="${whls[0]}"
    got=$(uvx --from "${whl}" press --version)
    test "${got}" = "press ${ver}"
    echo "PyPI wheel smoke passed: ${got}"
    node --check npm/template-press/bin/press.js
    node --check npm/template-press/lib/run.js
    cp -R npm "${tmpdir}/npm"
    mkdir -p "${tmpdir}/npm/template-press/node_modules/@smorinlabs"
    plat=$(node -p "process.platform + '-' + process.arch")
    ln -s "${tmpdir}/npm/platform/${plat}" "${tmpdir}/npm/template-press/node_modules/@smorinlabs/template-press-${plat}"
    python3 - "${whl}" "${tmpdir}/npm/platform/${plat}/bin/press" <<'PY'
    import os, pathlib, stat, sys, zipfile
    whl, dest = sys.argv[1], pathlib.Path(sys.argv[2])
    dest.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(whl) as zf:
        entry = next(n for n in zf.namelist() if n.endswith(".data/scripts/press"))
        dest.write_bytes(zf.read(entry))
    os.chmod(dest, stat.S_IRWXU | stat.S_IRGRP | stat.S_IXGRP | stat.S_IROTH | stat.S_IXOTH)
    PY
    npm_got=$(node "${tmpdir}/npm/template-press/bin/press.js" --version)
    test "${npm_got}" = "press ${ver}"
    plat_pack=$(cd "${tmpdir}/npm/platform/${plat}" && npm pack --dry-run 2>&1)
    grep -Fq "bin/press" <<<"${plat_pack}"
    wrapper_pack=$(cd "${tmpdir}/npm/template-press" && npm pack --dry-run 2>&1)
    grep -Fq "bin/press.js" <<<"${wrapper_pack}"
    grep -Fq "lib/run.js" <<<"${wrapper_pack}"
    echo "npm wrapper smoke + strip-guard passed: ${npm_got}"

# Run all R26 packed `.crate` content and metadata guards across workspace packages
[group('build'), group('releases')]
check-packaging *args:
    bash scripts/check-packed-artifacts.sh --allow-dirty --no-verify --offline {{args}}

# Print the compiled CLI binary version (F080)
[group('releases'), group('debug')]
version:
    cargo run --quiet --locked --bin {{app_name}} -- --version

# Inspect version lockstep across workspace Cargo.toml manifests, release-please manifest, and latest v* tag (F079)
[group('releases'), group('debug')]
release-status:
    #!/usr/bin/env bash
    set -euo pipefail
    meta=$(cargo metadata --no-deps --format-version 1 --offline --locked)
    python3 - "$meta" <<'PY'
    import json, pathlib, subprocess, sys
    meta = json.loads(sys.argv[1])
    pkgs = {p["name"]: p["version"] for p in meta["packages"]}
    manifest = json.loads(pathlib.Path(".release-please-manifest.json").read_text(encoding="utf-8"))
    manifest_ver = manifest.get(".")
    tag = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", "--match", "v*"],
        capture_output=True, text=True, check=False,
    ).stdout.strip() or "(none)"
    print("Workspace versions:")
    for name in sorted(pkgs):
        print(f"  {name}: {pkgs[name]}")
    print(f"Release-Please manifest (.): {manifest_ver or '(unreleased / {})'}")
    print(f"Latest v* git tag:           {tag}")
    unique = set(pkgs.values())
    if len(unique) != 1:
        print(f"ERROR: workspace package versions diverged: {sorted(unique)}", file=sys.stderr)
        sys.exit(1)
    root_ver = next(iter(unique))
    if manifest_ver is not None and manifest_ver != root_ver:
        print(f"ERROR: .release-please-manifest.json ({manifest_ver}) != Cargo.toml ({root_ver})", file=sys.stderr)
        sys.exit(1)
    print(f"OK: workspace manifests are in lockstep at {root_ver}")
    PY

# Enforce workspace dependency bans, advisories, licenses, and sources across all features (R02)
[group('dev')]
deny:
    cargo deny --workspace --all-features check

# Run RustSec advisory audit against Cargo.lock with warnings denied (R13)
[group('dev')]
audit:
    cargo audit --deny warnings

# Check every tracked shell script with ShellCheck
[group('dev')]
check-shell:
    bash scripts/check-shell.sh

# Check that mise.toml, the Flox environment, and the other version pins agree (ADR 0002)
[group('dev')]
check-tool-drift:
    python3 -B -m unittest discover -s scripts -p 'test_tool_drift.py'
    python3 -B scripts/check_tool_drift.py

# Validate GitHub Actions workflows with actionlint, zizmor, R08 permissions, and R20 SHA-pin comments
[group('dev')]
check-workflows:
    actionlint
    zizmor .github/
    bash scripts/check-workflow-permissions.sh
    bash scripts/check-action-pin-comments.sh
    python3 -B scripts/check_runner_labels.py

# Run all non-compiling CI hygiene gates (formatting, ast-grep security, workflows, shell, mdBook, lychee)
[group('dev')]
ci-hygiene: format-check check-files security check-hygiene check-shell check-tool-drift check-workflows
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    bash scripts/test-check-shell.sh
    bash scripts/test-check-large-files.sh
    bash scripts/test-security-rules.sh
    bash scripts/test-committed.sh
    bash scripts/test-check-cargo-lock.sh
    python3 -B -m unittest discover -s scripts -p 'test_test_changed.py'
    tmpdir=$(mktemp -d)
    trap 'rm -rf "$tmpdir"' EXIT
    just docs-build "${tmpdir}/docs-book"
    just docs-check

# Run local CI parity checks for the current OS (override via LOCAL_CI_OS_OVERRIDE=Linux|Darwin; pass --dry-run to preview)
[group('workflow')]
[positional-arguments]
ci-local *args:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    dry_run=0
    for arg in "$@"; do
        case "$arg" in
            --dry-run) dry_run=1 ;;
            *) echo "Unknown option for ci-local: $arg (supported: --dry-run)" >&2; exit 2 ;;
        esac
    done
    raw_os="${LOCAL_CI_OS_OVERRIDE:-$(uname -s)}"
    case "$raw_os" in
        Darwin|darwin|macOS|macos) target_os="macos" ;;
        Linux|linux)               target_os="linux" ;;
        *) echo "Unsupported OS for ci-local: ${raw_os}" >&2; exit 1 ;;
    esac

    host_arch=$(uname -m)
    case "$host_arch" in
        x86_64|aarch64|arm64) wrapper_arch_supported=1 ;;
        *) wrapper_arch_supported=0 ;;
    esac
    echo "[ci-local] target_os=${target_os} arch=${host_arch} (raw=${raw_os})"

    semver_baseline_tag() {
        local validate_remote="${1:-0}"
        local merged_tags tag all_local_tags
        merged_tags=$(git tag --list 'v*' --sort=-version:refname --merged HEAD) || return 3
        while IFS= read -r tag; do
            [ -n "${tag}" ] || continue
            if git cat-file -e "${tag}:Cargo.toml" 2>/dev/null \
                && git cat-file -e "${tag}:crates/core/Cargo.toml" 2>/dev/null \
                && git cat-file -e "${tag}:src/lib.rs" 2>/dev/null; then
                printf '%s\n' "${tag}"
                return 0
            fi
        done <<<"${merged_tags}"
        all_local_tags=$(git tag --list 'v*') || return 3
        if [ -z "${all_local_tags}" ]; then
            if [ "${validate_remote}" -eq 1 ]; then
                if git ls-remote --exit-code --tags origin 'refs/tags/v*' >/dev/null 2>&1; then
                    echo "[ci-local] FAIL: origin has v* tags but none are fetched locally; run: git fetch --tags" >&2
                    return 2
                fi
            else
                return 4
            fi
        fi
        return 1
    }

    semver_rc=0
    semver_tag=""
    if [ "$target_os" = "linux" ]; then
        if [ "$dry_run" -eq 1 ]; then
            semver_tag=$(semver_baseline_tag 0) || semver_rc=$?
            if [ "$semver_rc" -eq 3 ]; then
                exit "$semver_rc"
            fi
        else
            semver_tag=$(semver_baseline_tag 1) || semver_rc=$?
            if [ "$semver_rc" -gt 1 ]; then
                exit "$semver_rc"
            fi
        fi
    fi

    if [ "$dry_run" -eq 1 ]; then
        echo "[ci-local] dry-run plan:"
        echo "  - prereq checks for target_os=${target_os}"
        echo "  - just ci-hygiene"
        echo "  - just check-lockfile"
        echo "  - just check-large-files"
        echo "  - just press-verify"
        echo "  - just check-gitleaks"
        echo "  - just check-committed"
        echo "  - just deny"
        echo "  - CARGO_BUILD_WARNINGS=deny just lint"
        echo "  - just test"
        echo "  - just docs-api"
        echo "  - just check-packaging"
        echo "  - just lib-check"
        echo "  - just install-check"
        if [ "$target_os" = "linux" ]; then
            echo "  - just msrv-check"
            if [ "$semver_rc" -eq 0 ]; then
                echo "  - just semver-check ${semver_tag}"
            elif [ "$semver_rc" -eq 4 ]; then
                echo "  - [ci-local] semver-check (no local v* tags; remote tag check runs during non-dry-run execution)"
            else
                echo "  - [ci-local] SKIP (no prior v* release tag): semver-check"
            fi
            echo "  - just coverage"
            if [ "$wrapper_arch_supported" -eq 1 ]; then
                echo "  - just install-smoke-wrappers"
            else
                echo "  - [ci-local] SKIP (Linux x64/ARM64 only; current arch=${host_arch}): install-smoke-wrappers"
            fi
        else
            echo "  - [ci-local] SKIP (Linux-only): msrv-check (ci.yml msrv-floor runs on ubuntu-latest)"
            echo "  - [ci-local] SKIP (Linux-only): semver-check (ci.yml semver-checks runs on ubuntu-latest)"
            echo "  - [ci-local] SKIP (Linux-only): coverage (ci.yml coverage runs on ubuntu-latest)"
            echo "  - [ci-local] SKIP (Linux-only): install-smoke-wrappers (ci.yml PyPI/npm wrapper smoke runs on ubuntu-latest)"
        fi
        exit 0
    fi

    # Prerequisite checks (fail fast with actionable install commands)
    missing=0
    require_cmd() {
        local cmd="$1"
        local hint="$2"
        if ! command -v "$cmd" >/dev/null 2>&1; then
            printf '[ci-local] MISSING %s -> %s\n' "$cmd" "$hint" >&2
            missing=$((missing + 1))
        fi
    }
    require_cmd rustup "make bootstrap"
    require_cmd cargo "make bootstrap"
    require_cmd just "make bootstrap"
    if command -v rustup >/dev/null 2>&1; then
        installed_components=$(rustup component list --installed)
        for comp in rustfmt clippy; do
            if ! grep -q "^${comp}-" <<<"$installed_components"; then
                printf '[ci-local] MISSING rustup component %s -> rustup component add %s\n' "$comp" "$comp" >&2
                missing=$((missing + 1))
            fi
        done
        if [ "$target_os" = "linux" ]; then
            if ! grep -q '^llvm-tools-' <<<"$installed_components"; then
                printf '[ci-local] MISSING rustup component llvm-tools-preview -> rustup component add llvm-tools-preview\n' >&2
                missing=$((missing + 1))
            fi
            msrv=$(sed -n 's/^rust-version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n 1)
            if [ -n "$msrv" ] && ! rustup toolchain list | grep -qE "^${msrv}([.-]|$)"; then
                printf '[ci-local] MISSING MSRV toolchain %s -> rustup toolchain install %s --profile minimal --no-self-update\n' "$msrv" "$msrv" >&2
                missing=$((missing + 1))
            fi
        fi
    fi
    for entry in \
        "cargo-nextest:just install-tool cargo-nextest@0.9.146" \
        "cargo-deny:just install-tool cargo-deny@0.20.2" \
        "dprint:just install-tool dprint@0.57.4" \
        "ast-grep:just install-tool ast-grep@0.45.3" \
        "editorconfig-checker:just install-tool ubi:editorconfig-checker/editorconfig-checker@v4.0.2" \
        "ryl:just install-tool ryl@0.22.0" \
        "typos:just install-tool typos-cli@1.50.3" \
        "actionlint:just install-tool ubi:rhysd/actionlint@v1.7.12" \
        "zizmor:just install-tool ubi:zizmorcore/zizmor@v1.30.1" \
        "shellcheck:bash scripts/install-shellcheck.sh" \
        "mdbook:just install-tool mdbook@0.5.4" \
        "lychee:just install-tool ubi:lycheeverse/lychee@lychee-v0.24.2" \
        "gitleaks:just install-tool ubi:gitleaks/gitleaks@v8.30.1"
    do
        cmd="${entry%%:*}"
        hint="${entry#*:}"
        require_cmd "$cmd" "$hint"
    done
    if git rev-parse --verify --quiet "origin/main^{commit}" >/dev/null 2>&1; then
        ahead=$(git rev-list --count "origin/main..HEAD")
        if [ "${ahead}" -gt 0 ]; then
            require_cmd committed "just install-tool committed@{{committed_version}}"
        fi
    fi
    if [ "$target_os" = "linux" ]; then
        require_cmd cargo-llvm-cov "just install-tool cargo-llvm-cov@0.9.1"
        if [ "$wrapper_arch_supported" -eq 1 ]; then
            require_cmd uv "install uv (https://docs.astral.sh/uv/)"
            require_cmd node "install Node.js for npm wrapper smoke"
            require_cmd npm "install npm for wrapper packaging"
        fi
        if [ "$semver_rc" -eq 0 ]; then
            require_cmd cargo-semver-checks "just install-tool cargo-semver-checks@0.51.0"
        fi
    fi
    if [ "$missing" -ne 0 ]; then
        echo "[ci-local] Aborting: ${missing} required prerequisite(s) missing." >&2
        exit 1
    fi

    # Build with ci.yml's settings in a separate folder. A pass cleans that folder. A failure keeps
    # it, so that a retry is fast.
    export CARGO_TARGET_DIR="${PWD}/target/ci-local" CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0

    just ci-hygiene
    just check-lockfile
    just check-large-files
    just press-verify
    just check-gitleaks
    just check-committed
    just deny
    CARGO_BUILD_WARNINGS=deny just lint
    just test
    just docs-api
    just check-packaging
    just lib-check
    just install-check
    if [ "$target_os" = "linux" ]; then
        just msrv-check
        if [ "$semver_rc" -eq 0 ]; then
            just semver-check "${semver_tag}"
        else
            echo "[ci-local] SKIP (no prior v* release tag): semver-check"
        fi
        just coverage
        if [ "$wrapper_arch_supported" -eq 1 ]; then
            just install-smoke-wrappers
        else
            echo "[ci-local] SKIP (Linux x64/ARM64 only; current arch=${host_arch}): install-smoke-wrappers"
        fi
    else
        echo "[ci-local] SKIP (Linux-only): msrv-check (ci.yml msrv-floor runs on ubuntu-latest)"
        echo "[ci-local] SKIP (Linux-only): semver-check (ci.yml semver-checks runs on ubuntu-latest)"
        echo "[ci-local] SKIP (Linux-only): coverage (ci.yml coverage runs on ubuntu-latest)"
        echo "[ci-local] SKIP (Linux-only): install-smoke-wrappers (ci.yml PyPI/npm wrapper smoke runs on ubuntu-latest)"
    fi
    # CARGO_TARGET_DIR limits this to `target/ci-local`.
    python3 scripts/clean_target.py all
    echo "[ci-local] All ${target_os} CI parity checks passed!"

# Run all read-only workspace quality gates in parallel (py P11; format-check then check-files first per R27/R29)
[group('test'), group('dev'), group('quick start')]
[parallel]
@check: format-check check-files security check-hygiene check-shell check-tool-drift lint typecheck test deny
    echo "All checks passed!"

alias ca := check

# ================================
# BLAZE LOCAL ACCELERATOR (OPT-IN)
# ================================

# Fast local edit-loop check on default workspace via Blaze, falling back cleanly to Cargo
[group('blaze')]
blaze-check:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v blaze >/dev/null 2>&1; then
        exec blaze check
    fi
    echo "blaze not found on PATH — falling back to cargo check (install: just install-blaze)" >&2
    exec cargo check --workspace --all-targets --locked

# Fast local edit-loop test on default workspace via Blaze, falling back cleanly to Cargo
[group('blaze')]
[positional-arguments]
blaze-test *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v blaze >/dev/null 2>&1; then
        if [ "$#" -gt 0 ]; then
            exec blaze test "$@"
        fi
        exec blaze test
    fi
    echo "blaze not found on PATH — falling back to cargo test (install: just install-blaze)" >&2
    if [ "$#" -gt 0 ]; then
        exec cargo test --workspace --locked "$@"
    fi
    exec cargo test --workspace --locked

# Fast local run of the press CLI binary via Blaze, falling back cleanly to Cargo
[group('blaze')]
[positional-arguments]
blaze-run *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if command -v blaze >/dev/null 2>&1; then
        if [ "$#" -gt 0 ]; then
            exec blaze run --bin {{app_name}} -- "$@"
        fi
        exec blaze run --bin {{app_name}}
    fi
    echo "blaze not found on PATH — falling back to cargo run (install: just install-blaze)" >&2
    if [ "$#" -gt 0 ]; then
        exec cargo run --bin {{app_name}} -- "$@"
    fi
    exec cargo run --bin {{app_name}}

# Show Blaze version vs. rust-toolchain.toml and probe default + optional feature compatibility (P09)
[group('blaze'), group('debug')]
blaze-status:
    #!/usr/bin/env bash
    set -euo pipefail
    channel=$(sed -n 's/^channel[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' rust-toolchain.toml 2>/dev/null || echo "unknown")
    echo "=== Blaze Local Accelerator Status ==="
    echo "rust-toolchain.toml channel : ${channel} (Cargo-authoritative for CI, MSRV, clippy, rustfmt, releases)"
    if ! command -v blaze >/dev/null 2>&1; then
        echo "blaze                       : not installed (optional; run \`just install-blaze\` for instructions)"
        exit 0
    fi
    blaze_ver=$(blaze --version 2>&1 || echo "unknown")
    echo "blaze                       : ${blaze_ver}"
    echo ""
    probe_blaze() {
        local label="$1"
        shift
        local out rc
        rc=0
        out=$(blaze "$@" 2>&1) || rc=$?
        if [ "$rc" -eq 0 ]; then
            printf '  %-25s : PASS\n' "$label"
        elif grep -q "unknown flag \`--features\`" <<<"$out"; then
            printf '  %-25s : UNSUPPORTED BY CLI (blaze rejects --features; Cargo-authoritative)\n' "$label"
        elif grep -q "crate :: routes" <<<"$out"; then
            printf '  %-25s : BLOCKED (utoipa-axum routes! macro-call-failed in crates/web; Cargo-authoritative)\n' "$label"
        else
            local first_err
            first_err=$(grep -m1 "error" <<<"$out" || printf 'exit %d' "$rc")
            printf '  %-25s : FAIL (%s; fall back to Cargo)\n' "$label" "$first_err"
        fi
    }
    echo "Live compatibility probes:"
    probe_blaze "default workspace" check
    probe_blaze "core crate" check -p template-press-core
    probe_blaze "root library crate" check -p template-press
    echo ""
    echo "Upstream issue & feature policy (re-probed in P09 on blaze 0.20261127.0):"
    echo "  #598 (utoipa-gen 6.0.1)   : RESOLVED in isolated probe; web crate check still blocked by utoipa-axum 0.3.0 routes! macro"
    echo "  #1826 (metrics-util/prom) : RESOLVED in isolated probe (metrics 0.24.6 + metrics-exporter-prometheus 0.18.3 pass)"
    echo "  otel (0.33 / t-otel 0.34) : PASS in isolated probe; CLI lacks --features so Cargo remains authoritative"
    echo "  core/library loop         : \`blaze test -p template-press-core\` and \`blaze build -p template-press-cli --bin press\` pass"
    echo "  http_adapter_boundary     : Cargo-authoritative while blaze hits async-lock easy_wrapper! macro resolution"
    echo "  cli binary/insta/proptest : Cargo-authoritative while blaze skips ring C objs and virtualizes CARGO_MANIFEST_DIR"

# Print official Blaze installer instructions and caveats (pass `apply` to run the installer)
[group('blaze'), group('install')]
install-blaze mode="":
    #!/usr/bin/env bash
    set -euo pipefail
    echo "Blaze (https://github.com/indexable-inc/blaze) is an OPTIONAL local edit-loop accelerator."
    echo ""
    echo "Official installer:"
    echo "  curl -fsSL https://ix.dev/blaze | sh"
    echo ""
    echo "Caveats:"
    echo "  - Supported platforms: macOS Apple Silicon (arm64) and Linux (x86_64 / arm64, glibc >= 2.34)."
    echo "  - Builds with Blaze's own pinned nightly toolchain (ignores rust-toolchain.toml and MSRV)."
    echo "  - Cargo remains authoritative for CI, MSRV, clippy, rustfmt, coverage, deny, and releases."
    echo "  - Optional web/metrics features stay on Cargo while upstream #598 and #1826 remain open."
    if [ "{{mode}}" = "apply" ] || [ "{{mode}}" = "--apply" ]; then
        echo ""
        echo "Running official Blaze installer..."
        curl -fsSL https://ix.dev/blaze | sh
        if [ ! -d "${BLAZE_HOME:-$HOME/.blaze}/v2/toolchain" ]; then
            echo ""
            echo "Note: upstream indexable-inc/blaze#2465 — if \`blaze check\` reports a missing" >&2
            echo "toolchain manifest under ~/.blaze/v2/toolchain, extract the \`toolchain/\`" >&2
            echo "directory from the matching release tarball into ~/.blaze/v2/toolchain/." >&2
        fi
    else
        echo ""
        echo "Run \`just install-blaze apply\` to execute the installer directly."
    fi

# ================================
# DOCUMENTATION & API DOCS (R81, R82)
# ================================

# Build the mdBook documentation site into book/ (or an explicit dest dir) (R81)
[group('docs')]
[positional-arguments]
docs-build *args:
    #!/usr/bin/env bash
    set -euo pipefail
    dest="${1:-}"
    if [ -n "$dest" ]; then
        mdbook build --dest-dir "$dest"
    else
        mdbook build
    fi

# Serve the mdBook documentation locally with live reload (R81 F351)
[group('docs')]
docs-dev:
    mdbook serve --open

# Initialize a new mdBook scaffold (new-book-only; never pass --theme per R81 F352)
[group('docs')]
docs-init:
    mdbook init

# Remove generated mdBook output under book/ (R81)
[group('docs')]
docs-clean:
    mdbook clean

# Verify offline internal Markdown links across the repository with lychee (R82 F349)
[group('docs'), group('dev')]
docs-check:
    lychee --offline --no-progress --root-dir "$(pwd)" .

# Build workspace rustdoc API reference across all features with warnings denied (R82 F353)
[group('docs'), group('dev')]
docs-api:
    RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --all-features --document-private-items

# Build workspace rustdoc API reference (Windows-shell compatible; relies on RUSTDOCFLAGS=-D warnings)
[group('docs')]
ci-docs-api:
    cargo doc --locked --workspace --no-deps --all-features --document-private-items

# ================================
# COMMUNITY & CONTRIBUTORS (R47)
# ================================

# Update CONTRIBUTORS.md locally via contributors-please (render if state exists, else non-interactive init)
[group('docs'), group('dev')]
update-contributors:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -f .contributors.jsonl ]; then
        {{contributors_runner}} render --config-file .contributors.yml
    else
        origin_url=$(git remote get-url origin 2>/dev/null || true)
        owner_repo=$(printf '%s\n' "$origin_url" | sed -E 's#^(https?://[^/]+/|ssh://git@[^/]+/|git@[^:]+:)##; s#\.git$##')
        owner="${owner_repo%%/*}"
        repo="${owner_repo#*/}"
        if [ -z "$owner" ] || [ -z "$repo" ] || [ "$owner" = "$repo" ]; then
            owner="smorinlabs"
            repo="template-press-rs"
        fi
        server_args=()
        if [ -n "${GITHUB_SERVER_URL:-}" ]; then
            server_args=(--github-server-url "${GITHUB_SERVER_URL}")
        fi
        {{contributors_runner}} init --non-interactive \
            --owner "$owner" \
            --repo "$repo" \
            --config-file .contributors.yml \
            "${server_args[@]}"
    fi

alias contributors := update-contributors

# ================================
# DEBUG & DIAGNOSTICS
# ================================

# Collect system, toolchain, and workspace information for debugging
[group('debug')]
debug-info:
    #!/usr/bin/env bash
    set -euo pipefail
    export PATH="${HOME}/.local/bin:${CARGO_HOME:-$HOME/.cargo}/bin:${PATH}"
    echo "## Debug Information"
    echo ""
    echo "### System"
    echo "- Date: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    echo "- OS: $(uname -s) $(uname -r)"
    echo "- Arch: $(uname -m)"
    echo "- Git branch: $(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo 'unknown')"
    echo ""
    echo "### Rust & Dev Tools"
    echo "- rustc: $(rustc --version 2>/dev/null || echo 'not found')"
    echo "- cargo: $(cargo --version 2>/dev/null || echo 'not found')"
    echo "- active toolchain: $(rustup show active-toolchain 2>/dev/null || echo 'not found')"
    echo "- clippy: $(cargo clippy --version 2>/dev/null || echo 'not found')"
    echo "- rustfmt: $(cargo fmt --version 2>/dev/null || echo 'not found')"
    echo "- cargo-deny: $(cargo deny --version 2>/dev/null || echo 'not found')"
    echo "- cargo-audit: $(cargo audit --version 2>/dev/null || echo 'not found')"
    echo "- cargo-nextest: $(cargo nextest --version 2>/dev/null | head -n 1 || echo 'not found')"
    echo "- cargo-insta: $(cargo insta --version 2>/dev/null || echo 'not found')"
    echo "- cargo-llvm-cov: $(cargo llvm-cov --version 2>/dev/null || echo 'not found')"
    echo "- just: $(just --version 2>/dev/null || echo 'not found')"
    echo "- lefthook: $(lefthook version 2>/dev/null || echo 'not found')"
    echo "- dprint: $(dprint --version 2>/dev/null || echo 'not found')"
    echo "- ast-grep: $(ast-grep --version 2>/dev/null || echo 'not found')"
    echo "- committed: $(committed --version 2>/dev/null || echo 'not found')"
    echo "- gitleaks: $(gitleaks --version 2>/dev/null || echo 'not found')"
    echo "- editorconfig-checker: $(editorconfig-checker --version 2>/dev/null || echo 'not found')"
    echo "- ryl: $(ryl --version 2>/dev/null || echo 'not found')"
    echo "- typos: $(typos --version 2>/dev/null || echo 'not found')"
    echo "- actionlint: $(actionlint --version 2>/dev/null | head -n 1 || echo 'not found')"
    echo "- zizmor: $(zizmor --version 2>/dev/null || echo 'not found')"
    echo "- shellcheck: $(shellcheck --version 2>/dev/null | sed -n '2p' || echo 'not found')"
    echo "- mdbook: $(mdbook --version 2>/dev/null || echo 'not found')"
    echo "- lychee: $(lychee --version 2>/dev/null || echo 'not found')"
    echo "- blaze (optional): $(blaze --version 2>/dev/null || echo 'not installed')"
    echo ""
    echo "### Build Output"
    debug_mib=$(du -sk target/debug 2>/dev/null | awk '{ print int($1 / 1024) }' || true)
    echo "- target/debug: ${debug_mib:-0} MiB"
    if [ "${debug_mib:-0}" -gt "{{debug_size_limit_mib}}" ]; then
        echo "- WARNING: target/debug is over {{debug_size_limit_mib}} MiB: run \`just clean\`"
    fi
    echo ""
    echo "### Workspace Manifest"
    echo "- Package: {{package_name}}"
    echo "- Primary binary: {{app_name}}"
    echo "- Toolchain file: $(tr '\n' ' ' < rust-toolchain.toml 2>/dev/null || echo 'missing')"
