# npm packaging for `template-press` (`press`)

Uses the esbuild-style optional-dependency layout so `npx template-press` and
`npm install -g template-press` download only the prebuilt native binary for
the user's platform (zero postinstall scripts, zero compile step):

- `npm/template-press/` (`template-press`) — unscoped wrapper exposing `bin.press`
  (`bin/press.js` -> `lib/run.js`), with `optionalDependencies` pinned to the
  five platform packages at the matching release version.
- `npm/platform/linux-x64/` (`@smorinlabs/template-press-linux-x64`) — statically
  linked `x86_64-unknown-linux-musl` binary (`bin/press`).
- `npm/platform/linux-arm64/` (`@smorinlabs/template-press-linux-arm64`) — statically
  linked `aarch64-unknown-linux-musl` binary (`bin/press`).
- `npm/platform/darwin-x64/` (`@smorinlabs/template-press-darwin-x64`) — Intel
  macOS binary (`bin/press`).
- `npm/platform/darwin-arm64/` (`@smorinlabs/template-press-darwin-arm64`) — Apple
  Silicon macOS binary (`bin/press`).
- `npm/platform/win32-x64/` (`@smorinlabs/template-press-win32-x64`) — Windows
  x64 binary (`bin/press.exe`).

Checked-in `version` fields stay at `"0.0.0"`. At release time,
`.github/workflows/publish.yml` stamps the release version from the `v*` tag,
extracts each platform's compiled `press` binary from the `build-wheels`
artifacts, verifies `npm pack --dry-run` includes the expected executable,
and publishes the platform packages before `template-press` via npm Trusted
Publishing (OIDC). Prerelease versions (`vX.Y.Z-*`) publish under `--tag next`;
stable versions use npm's default `latest` tag.

## First-Time npm Bootstrap

npm requires each package to exist on the registry before a Trusted Publisher
can be attached. Before the first automated OIDC release:

1. Publish a one-time `0.0.0` placeholder for each absent platform package
   (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`, `win32-x64`) using the checked-in
   manifests: `(cd npm/platform/<plat> && npm publish --access public)`.
2. Register a GitHub Actions Trusted Publisher on npmjs.com for `template-press`
   and all five `@smorinlabs/template-press-*` packages (owner `smorinlabs`,
   repo `template-press-rs`, workflow `publish.yml`, environment `npm`) and
   select **Allow npm publish** on each Trusted Publisher.
