# npm packaging for `template-press` (`press`)

Uses the esbuild-style optional-dependency layout so `npx template-press` and
`npm install -g template-press` download only the prebuilt native binary for
the user's platform (zero postinstall scripts, zero compile step):

- `npm/template-press/` (`template-press`) — unscoped wrapper exposing `bin.press`
  (`bin/press.js` -> `lib/run.js`), with `optionalDependencies` pinned to the
  four platform packages at the matching release version.
- `npm/platform/linux-x64/` (`@smorinlabs/template-press-linux-x64`) — statically
  linked `x86_64-unknown-linux-musl` binary (`bin/press`).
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
Publishing (OIDC).
