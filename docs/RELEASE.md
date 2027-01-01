# Release Process

TemplatePress 6.0.1 is the first published Rust release after the Python 5.x series.
The `v6.0.0` tag exists, but its release workflows failed and no registry received it.
**Merging the separate Release PR starts publication.** Check each registry independently before announcing a release.

| Workflow                               | Trigger                                      | Responsibility                                                                                                                               |
| -------------------------------------- | -------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `.github/workflows/release-please.yml` | Push to `main` or manual dispatch            | Opens or updates the Release PR. When that PR merges, creates a draft GitHub Release and pushes the version tag.                             |
| `.github/workflows/publish.yml`        | Tag `v*` or manual dispatch on a version tag | Checks the release and handles crates.io, TestPyPI, PyPI and npm.                                                                            |
| `.github/workflows/release.yml`        | Pull request or tag `v*`                     | Plans binary distribution on PRs. On tags, builds and uploads the CLI archives, installers and checksums, then publishes the GitHub Release. |

---

## 1. Prepare and review the release

### First Rust release

> **Completed.** These steps record how the first Rust release was prepared.
> For every new version, follow [Later releases](#later-releases).

1. Keep the three manifests at `0.1.0` and `.release-please-manifest.json` at `{}`
   in the preparation PR. Include the [Release Please version override](https://github.com/googleapis/release-please#how-do-i-change-the-version-number)
   on its own line in the commit body and preserve it when merging.

   ```text
   Release-As: 6.0.0
   ```

2. Check the `release-please.yml` run on `main`. Confirm that it created or updated
   `chore(release): publish v6.0.0`. Stop if the job was skipped, the PR is missing,
   or the proposed version differs.
3. Review the generated Release PR. Check that `Cargo.toml`, `crates/core/Cargo.toml`,
   `crates/cli/Cargo.toml`, both local dependency versions, the three workspace entries
   in `Cargo.lock`, and the `.` entry in `.release-please-manifest.json` agree on `6.0.0`.
   Review `CHANGELOG.md` for the Python-to-Rust migration and the change from `tpress`
   to `press`. From a clean checkout of the proposed release, verify the packages.

   ```sh
   cargo publish --workspace --locked --registry crates-io --dry-run
   ```

   All three packages must report `6.0.0` and finish verification without uploading.
   Check the public author metadata in the packaged manifests.
4. Before approving the Release PR, confirm the registry owners, trusted publishers
   and GitHub environment protections in section 4. For the first manual crates.io
   upload, leave `CRATES_IO_TRUSTED_PUBLISHING` unset or false and `CRATES_IO_TOKEN`
   unset. The crates.io upload job then skips. **TestPyPI, PyPI, npm and GitHub
   Releases run independently of this setting.**
5. Merge the Release PR only when authorized to start distribution. Verify that tag
   `v6.0.0` points to the reviewed release on `main`. The tag starts `publish.yml` and
   `release.yml`. TestPyPI can publish automatically.
   PyPI waits for TestPyPI, while npm uses the built wheels directly.
6. For the [first publication of each crate](https://forge.rust-lang.org/infra/docs/trusted-publishing.html),
   use the intended crates.io owner account. At the verified tag, repeat the dry run
   and confirm the versions before creating a short-lived token. Publish manually
   only after approval. Check `template-press-core`, `template-press` and
   `template-press-cli` individually on crates.io, including after a partial failure.
   Revoke the token even if the upload fails. Configure the trusted publisher on
   each crate before enabling automated uploads for subsequent releases.

### Later releases

Release Please reads Conventional Commits on `main` and proposes the next version.
The Rust updater handles the workspace versions and `Cargo.lock`. The changelog
includes features, fixes, performance improvements, reverts and documentation.
Review the generated files and check the distributions before each release.

1. Confirm that `CRATES_IO_TRUSTED_PUBLISHING` is `true` and that all three crates
   list this repository as a trusted publisher. Otherwise the crates.io job skips or fails.
2. Merge the Release PR with a merge commit. This creates the `v*` tag and starts
   `publish.yml` and `release.yml`. TestPyPI publishes without approval.
3. Open the `publish.yml` run and approve the `crates-io`, `pypi` and `npm`
   environments. They can ask for approval at different times. If `publish-crates-io`
   says skipped, recheck step 1.
4. Check the new version on crates.io, PyPI and npm. npm can take several minutes
   to show every package after the job succeeds.

The `draft` and `force-tag-creation` options in `release-please-config.json`
let the binary build start while the GitHub Release is still a draft.

---

## 2. Crates.io Packaging Guards & Publication (`publish.yml`)

The `verify` job runs the following checks before the registry jobs can publish.

1. **Tag ancestry and version lockstep (`F074`):** The workflow ref must be a `v*` tag whose commit
   is an ancestor of `origin/main`, and its version `X.Y.Z` must match all three workspace
   `Cargo.toml` manifests and `.release-please-manifest.json`.
2. **Packed `.crate` content guards (`R26`, `OV-18`):** Executed via
   `bash scripts/check-packed-artifacts.sh` (also runnable locally via `just check-packaging`)
   across the **3 publishable crates** (`template-press-core`, `template-press`, and
   `template-press-cli`).
   - **Element 1 (`F039` file-set allow-list):** `cargo package -p <pkg> --list --no-verify --offline --locked`
     diffed in byte order (`LC_ALL=C`) against `ci/expected-packed-files/<pkg>.txt`.
   - **Element 2 (`F078` packaged-metadata):** Packs freshly (removing any prior `.crate` and
     aborting on nonzero exit), greps stderr for silent target-pruning or `include`+`exclude`
     warnings, extracts the `.crate` archive, diffs the packaged `{name, kind}` targets against
     `ci/expected-packaged-targets/<pkg>.json`, verifies `Cargo.toml.orig` is byte-identical to
     source `Cargo.toml`, and diffs the publish-facing metadata projection between source and
     extracted archive.
   - **Element 3:** The workflow separately runs `cargo publish --workspace --dry-run --locked`.
   - **Element 4:** Enforces explicit `[package] include` (including `README.md`, `LICENSE`, and
     `LICENSE-MIT`) with no `[package] exclude` in every publishable crate manifest.
3. **Public-API SemVer check (`R04`, `OV-18`):** Runs `obi1kenobi/cargo-semver-checks-action`
   (`feature-group: all-features`) on **both** `template-press-core` and
   `template-press` against the most recent prior Rust crate release tag (both on PRs in
   `ci.yml` and on release tags in `publish.yml`), skipping with a notice before the initial
   crate publication. On PRs, a commit that declares a breaking change (`feat!:` or a
   `BREAKING CHANGE:` footer) is checked as a major release, because Release Please raises the version
   only after the merge. The release-tag check always uses the real version.

For automated uploads, the separate `publish-crates-io` job requires both successful
verification and a configured authentication method. It runs in the protected
`crates-io` environment and uses `cargo publish --workspace --locked` to publish
`template-press-core`, `template-press` and `template-press-cli` in dependency order.

---

## 3. Pre-Built CLI Binary Distribution (`cargo-dist` `0.33.0`, `R68`)

`dist-workspace.toml` configures `cargo-dist` (`dist` `0.33.0`) in **follower mode**:

- **Targets:** `x86_64-unknown-linux-gnu` (`ubuntu-latest`),
  `aarch64-unknown-linux-gnu` (`ubuntu-24.04-arm`), `x86_64-apple-darwin`
  (`macos-latest`), `aarch64-apple-darwin` (`macos-latest`), and `x86_64-pc-windows-msvc`
  (`windows-latest`).
- **Artifacts per release:** `template-press-cli-<triple>.tar.xz` (Unix) / `.zip` (Windows) +
  `.sha256` per target, `template-press-cli-installer.sh`, `template-press-cli-installer.ps1`,
  `source.tar.gz` + `.sha256`, `sha256.sum`, and `dist-manifest.json`.
- **CLI archives:** `[dist.binaries]` selects only `press` for every target.
- **Release build profile (`R68` Subject B):** Root `Cargo.toml` sets `[profile.release]` to
  `lto = "fat"` and `codegen-units = 1` (deliberately leaving `opt-level`, `strip`, `panic`, and
  `debug` at Cargo defaults so end-user binaries retain panic backtraces and R67 exit semantics),
  and `[profile.dist]` inherits `release` with no `lto = "thin"` override. Downstream library
  consumers do not inherit `[profile.*]` tables from dependencies.
- **`cargo-binstall` compatibility:** No `[package.metadata.binstall]` block is required because
  `cargo-dist` archive names (`{name}-{target}.tar.xz`) and binary name (`press`) match
  `cargo-binstall`'s built-in GitHub release defaults.

### End-User Install Commands (`F220`, `OV-18`)

Standalone Rust library:

1. `cargo add template-press` (default `config` feature)
2. `cargo add template-press --no-default-features` (only the name-matching and file safety code)

CLI binary (`press` in `template-press-cli`):

1. `cargo binstall template-press-cli` (pre-built binary via GitHub Release metadata)
2. Shell installer (`template-press-cli-installer.sh` attached to each GitHub Release):
   ```bash
   curl --proto '=https' --tlsv1.2 -LsSf \
     https://github.com/smorinlabs/template-press-rs/releases/latest/download/template-press-cli-installer.sh | sh
   ```
3. PowerShell installer on Windows (`template-press-cli-installer.ps1` attached to each GitHub Release):
   ```powershell
   powershell -ExecutionPolicy Bypass -c "irm https://github.com/smorinlabs/template-press-rs/releases/latest/download/template-press-cli-installer.ps1 | iex"
   ```
4. `cargo install --locked template-press-cli` (source compile from crates.io)
5. PyPI (`uvx --from template-press press --version`, `uv tool install template-press`, or `pip install template-press`) — prebuilt `maturin` `bindings = "bin"` wheels (`v6.0.0+`, succeeding Python `template-press` `5.x`)
6. npm (`npx template-press --version` or `npm install -g template-press`) — unscoped wrapper `template-press` with `@smorinlabs/template-press-{linux-x64,linux-arm64,darwin-x64,darwin-arm64,win32-x64}` `optionalDependencies`

### PyPI (`maturin` `bindings = "bin"`) & npm Distribution (`publish.yml`)

Maturin builds seven binary wheels without Python bindings or a source distribution.
The ARM64 glibc wheel builds natively on `ubuntu-24.04-arm` because the manylinux2014
cross assembler lacks the `__ARM_ARCH` definition required by `ring`. Maturin cross-compiles
the ARM64 musl wheel on `ubuntu-latest`. The npm wrapper uses the static musl binary on
both glibc and musl Linux.

| Platform    | PyPI wheel target                                                                        | npm platform package suffix |
| ----------- | ---------------------------------------------------------------------------------------- | --------------------------- |
| Linux x64   | `x86_64-unknown-linux-gnu` (manylinux) and `x86_64-unknown-linux-musl` (musllinux 1.2)   | `linux-x64`                 |
| Linux ARM64 | `aarch64-unknown-linux-gnu` (manylinux) and `aarch64-unknown-linux-musl` (musllinux 1.2) | `linux-arm64`               |
| macOS x64   | `x86_64-apple-darwin`                                                                    | `darwin-x64`                |
| macOS ARM64 | `aarch64-apple-darwin`                                                                   | `darwin-arm64`              |
| Windows x64 | `x86_64-pc-windows-msvc`                                                                 | `win32-x64`                 |

- **PyPI** — `publish-testpypi` uploads all seven wheels automatically via
  `uv publish --trusted-publishing always`. After approval, `publish-pypi` uploads the same
  wheels to PyPI as `template-press`.
- **npm** — After approval, `publish-npm` extracts `press` or `press.exe` from the five
  musl, macOS and Windows wheels. It stamps all versions from the tag and checks the six
  tarballs with `npm pack --dry-run`. Before any upload, it checks that npm serves the
  current `latest` version of each platform package. If that check fails, nothing has been
  published to npm, and the job can be rerun. It then publishes the five platform packages,
  waits up to about 10 minutes until npm serves all of them, and then waits 5 more minutes
  for cached version lists to expire. Only then does it publish the `template-press`
  wrapper. Without the wait, npm can install the wrapper without its platform package. If
  the wait times out, rerun the job. It skips versions already on the registry.

### Updating `dist-workspace.toml`

`dist-workspace.toml` sets `allow-dirty = ["ci"]` so our R08/R09/R20/zizmor-hardened
`.github/workflows/release.yml` is preserved. Verify changes locally with `dist plan` (using
`cargo-dist` `0.33.0`); pull requests also run `dist plan` automatically in `release.yml`.

---

## 4. Required credentials, variables and GitHub environments

The `credential-preflight` jobs check for release automation credentials and crates.io
authentication separately. The crates.io check runs outside the protected environment.
An environment-only secret cannot enable that job. Configure the PyPI and npm
publishers separately before merging the Release PR.

| Surface                                      | Credential / Setting                                                                  | Required Permissions / Scope                                                                                                                                                                                                                                                                                                                                                                                                                     | Notes                                                                                                                                                                                                                  |
| -------------------------------------------- | ------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `release-please.yml` & `release.yml` undraft | **GitHub App (preferred):** `RELEASE_PLEASE_CLIENT_ID` + `RELEASE_PLEASE_PRIVATE_KEY` | Repository **Contents: Read & Write**, **Pull requests: Read & Write**                                                                                                                                                                                                                                                                                                                                                                           | Mints short-lived installation token via `actions/create-github-app-token@v3`. Required so tags trigger `publish.yml`/`release.yml` after the Release PR merges. `GITHUB_TOKEN` is never used by `release-please.yml`. |
| `release-please.yml` & `release.yml` undraft | **Fallback PAT:** `RELEASE_PLEASE_APP_TOKEN`                                          | Fine-grained PAT scoped to repo with **Contents** + **Pull requests: write**                                                                                                                                                                                                                                                                                                                                                                     | Used only if the GitHub App secrets are unset.                                                                                                                                                                         |
| `publish.yml` (crates.io)                    | **GitHub Environment:** `crates-io`                                                   | Configure required reviewers if manual approval before upload is desired                                                                                                                                                                                                                                                                                                                                                                         | Must match the environment name configured on crates.io Trusted Publishing.                                                                                                                                            |
| `publish.yml` (crates.io, preferred)         | **OIDC Trusted Publishing:** repo variable `CRATES_IO_TRUSTED_PUBLISHING=true`        | Register this repo, workflow `publish.yml`, and environment `crates-io` on crates.io for all 3 publishable crates (`-core`, root library, `-cli`)                                                                                                                                                                                                                                                                                                | Mints a short-lived token via `rust-lang/crates-io-auth-action` (`id-token: write`); no long-lived token stored.                                                                                                       |
| `publish.yml` (crates.io, fallback)          | **Token secret:** `CRATES_IO_TOKEN`                                                   | crates.io API token with `publish-new` / `publish-update` scope                                                                                                                                                                                                                                                                                                                                                                                  | Used only if `CRATES_IO_TRUSTED_PUBLISHING` is not `true`.                                                                                                                                                             |
| `publish.yml` (PyPI / TestPyPI)              | **GitHub Environments:** `testpypi` (auto), `pypi` (required reviewer)                | Register Trusted Publisher for `template-press` on TestPyPI and PyPI pointing at `smorinlabs/template-press-rs`, workflow `publish.yml`, environments `testpypi` / `pypi`                                                                                                                                                                                                                                                                        | Uses OIDC (`uv publish --trusted-publishing always`, `id-token: write`); zero stored PyPI tokens.                                                                                                                      |
| `publish.yml` (npm)                          | **GitHub Environment:** `npm` (required reviewer)                                     | First publish a one-time `0.0.0` placeholder for each absent `@smorinlabs/template-press-*` platform package (`(cd npm/platform/<plat> && npm publish --access public)`), then register Trusted Publishers on npmjs.com for `template-press` and all 5 `@smorinlabs/template-press-*` packages pointing at `smorinlabs/template-press-rs`, workflow `publish.yml`, environment `npm`, and select **Allow npm publish** on each Trusted Publisher | Uses OIDC with auto-provenance (`id-token: write`, Node 24 / `npm >= 11.5.1`); zero stored `NPM_TOKEN`. Prerelease versions (`vX.Y.Z-*`) publish under `--tag next`; stable versions use npm's default `latest` tag.   |

**Before merging the first Release PR with Linux ARM64 support**, publish the one-time
`0.0.0` placeholder for `@smorinlabs/template-press-linux-arm64` and register its trusted
publisher as described above. Otherwise npm publishing can stop after publishing only
some platforms.

### Downstream projects

To disable automated version proposals, remove `.github/workflows/release-please.yml`.
To skip only crates.io uploads, leave both crates.io authentication methods disabled.
Removing `.github/workflows/publish.yml` also disables the Python and npm releases.
To disable prebuilt binaries, review the GitHub Release publication step before
removing `.github/workflows/release.yml` and `dist-workspace.toml`. That workflow
publishes the draft created by Release Please.
