#!/usr/bin/env bash
# Press a copy of each public template with several shapes of names, then run `press verify` in each
# new project. The rules of the templates run commands, so uv, bun, node, pnpm, python3, and cargo
# must be installed.
#
# Usage: press-templates.sh PRESS FOLDER_WITH_TEMPLATES [TEMPLATE...]
set -euo pipefail

press=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
templates=$(cd "$2" && pwd)
shift 2
if [ "$#" -eq 0 ]; then
    set -- py-launch-blueprint ts-launch-blueprint rs-launch-blueprint
fi

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
failed=0

# try TEMPLATE SHAPE EXPECTED_EXIT PACKAGE REPO APP CLI DISPLAY
try() {
    local template=$1 shape=$2 expected=$3 repo=$5
    local copy="$work/$template-$shape" code=0
    echo "::group::press rebrand $template ($shape names)"
    git clone --quiet --no-hardlinks "$templates/$template" "$copy"
    git -C "$copy" remote set-url origin "https://github.com/smorinlabs/$template.git"
    {
        echo '[answers]'
        echo 'author = "Jane Dev"'
        echo 'email = "jane@example.com"'
        echo 'owner = "janedev"'
        echo "package_name = \"$4\""
        echo "repo_name = \"$repo\""
        echo "app_name = \"$6\""
        # Only the TypeScript template declares a command name.
        if [ "$template" = ts-launch-blueprint ]; then echo "cli_name = \"$7\""; fi
        echo "display_name = \"$8\""
    } >"$copy.toml"
    "$press" rebrand --target "$copy" --config "$copy.toml" || code=$?
    if [ "$code" -ne "$expected" ]; then
        echo "::error::$template ($shape names): press rebrand exited with $code, expected $expected"
        failed=1
    elif [ "$code" -ne 0 ]; then
        if [ -n "$(git -C "$copy" status --porcelain)" ]; then
            echo "::error::$template ($shape names): press rebrand refused, but it changed files"
            failed=1
        fi
    else
        git -C "$copy" remote set-url origin "https://github.com/janedev/$repo.git"
        if ! "$press" verify --target "$copy"; then
            echo "::error::$template ($shape names): press verify failed in the new project"
            failed=1
        fi
    fi
    echo "::endgroup::"
}

for template in "$@"; do
    unrelated=0
    if [ "$template" = rs-launch-blueprint ]; then
        # This template declares no crate names, so it refuses names that do not match each other.
        unrelated=2
        # Its Cargo.lock rule works offline, so it needs the packages to be downloaded already.
        cargo fetch --locked --manifest-path "$templates/$template/Cargo.toml"
    fi
    try "$template" same-shape 0 orbit_tool_kit orbit-tool-kit orbit_ctl orbit-ctl "Orbit Tool Kit"
    try "$template" one-word 0 zephyr zephyr zephyr zephyr Zephyr
    try "$template" unrelated "$unrelated" \
        zephyr nimbus-service-monorepo quartzapp fjordctl "Copper Lantern"
done
exit "$failed"
