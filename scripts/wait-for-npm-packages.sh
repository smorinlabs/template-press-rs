#!/usr/bin/env bash
# Wait until every given npm package can be downloaded at one exact version.
#
# npm accepts an upload before it serves it, and packages do not appear in upload order.
# The `template-press` wrapper lists its platform packages as optional dependencies, so npm
# installs the wrapper without an error when one of them is not available yet.
#
# npm serves two copies of a package's version list, which can update at different times.
# `npm view` reads the full list, as `npm install` does. `npm pack` reads the short list and
# downloads the tarball. Both must succeed.
#
# Usage: wait-for-npm-packages.sh VERSION_OR_TAG PACKAGE...
# Environment: NPM_WAIT_TIMEOUT (seconds, default 600), NPM_WAIT_INTERVAL (seconds, default 10)
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "usage: wait-for-npm-packages.sh VERSION PACKAGE..." >&2
  exit 2
fi

version=$1
shift
timeout=${NPM_WAIT_TIMEOUT:-600}
interval=${NPM_WAIT_INTERVAL:-10}

workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT

# A fresh cache for every attempt, so an earlier "not found" answer is never reused.
can_download() {
  local cache
  cache=$(mktemp -d "${workdir}/cache.XXXXXX") || exit 1
  local flags=(--cache "$cache" --prefer-online --fetch-retries=0 --fetch-timeout=30000)
  npm view "$1@${version}" version "${flags[@]}" >"${workdir}/last.log" 2>&1 &&
    npm pack "$1@${version}" --dry-run "${flags[@]}" >"${workdir}/last.log" 2>&1
}

SECONDS=0
for package in "$@"; do
  until can_download "$package"; do
    if [ "$SECONDS" -ge "$timeout" ]; then
      echo "FAIL: ${package}@${version} is not downloadable after ${SECONDS}s. Last npm output:" >&2
      cat "${workdir}/last.log" >&2
      exit 1
    fi
    echo "waiting for ${package}@${version} (${SECONDS}s)"
    sleep "$interval"
  done
  echo "ready: ${package}@${version} (${SECONDS}s)"
done

echo "All $# packages are ready."
