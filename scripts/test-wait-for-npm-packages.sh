#!/usr/bin/env bash
# Regression tests for scripts/wait-for-npm-packages.sh, using a fake `npm` on PATH.
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
script="$repo_root/scripts/wait-for-npm-packages.sh"

pass=0
fail=0
tmp_root="$(mktemp -d)"
trap 'rm -rf "$tmp_root"' EXIT

mkdir "$tmp_root/bin"
# Records "COMMAND SPEC". The call named by FAKE_SLOW fails its first FAKE_MISSES times.
cat >"$tmp_root/bin/npm" <<'NPM'
#!/usr/bin/env bash
case "$1 $3" in
  "view version" | "pack --dry-run") ;;
  *) echo "unexpected npm call: $*" >&2; exit 64 ;;
esac
echo "$1 $2" >>"$FAKE_LOG"
if [ "$1 $2" = "${FAKE_SLOW:-}" ] && [ "$(grep -cFx "$1 $2" "$FAKE_LOG")" -le "${FAKE_MISSES:-0}" ]; then
  echo "npm error code ETARGET" >&2
  exit 1
fi
NPM
chmod +x "$tmp_root/bin/npm"

check() {
  local want_rc="$1" want_calls="$2" want_text="$3" name="$4"
  shift 4
  export FAKE_LOG="$tmp_root/calls"
  : >"$FAKE_LOG"
  local rc=0 out calls
  out=$(PATH="$tmp_root/bin:$PATH" NPM_WAIT_INTERVAL=0 "$script" "$@" 2>&1) || rc=$?
  calls=$(paste -sd, - <"$FAKE_LOG")
  if [ "$rc" -eq "$want_rc" ] && [ "$calls" = "$want_calls" ] && grep -qF -- "$want_text" <<<"$out"; then
    echo "ok   $name"
    pass=$((pass + 1))
  else
    echo "FAIL $name (exit $rc wanted $want_rc, calls [$calls] wanted [$want_calls]): $out" >&2
    fail=$((fail + 1))
  fi
}

A="view a@1.0.0,pack a@1.0.0"
B="view b@1.0.0,pack b@1.0.0"
check 0 "$A,$B" "All 2 packages are ready." "checks both version lists for every package" 1.0.0 a b
FAKE_SLOW="view b@1.0.0" FAKE_MISSES=2 \
  check 0 "$A,view b@1.0.0,view b@1.0.0,$B" "waiting for b@1.0.0" "waits for the full version list" 1.0.0 a b
FAKE_SLOW="pack b@1.0.0" FAKE_MISSES=1 \
  check 0 "$A,$B,$B" "waiting for b@1.0.0" "waits for the short version list and tarball" 1.0.0 a b
FAKE_SLOW="view a@1.0.0" FAKE_MISSES=99 NPM_WAIT_TIMEOUT=0 \
  check 1 "view a@1.0.0" "npm error code ETARGET" "stops at the limit and shows the npm error" 1.0.0 a b
check 2 "" "usage:" "rejects a missing package list" 1.0.0

echo "${pass} passed, ${fail} failed"
[ "$fail" -eq 0 ]
