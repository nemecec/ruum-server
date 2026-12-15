#!/usr/bin/env bash
# The runtime API's caller network check in the deploy (card RT-GATE, backlog T-252; tests/run.sh):
#
#   tests/runtime-network.sh [<dir>...]     check the dirs (default: the staging deploy, deploy/staging)
#   tests/runtime-network.sh --self-test    the check refuses each bad variant and passes a good one
#
# The runtime API (crates/ruum-runtime-api) does not start without RUUM_RUNTIME_CALLER_NETWORK=core.
# Its only other value, none-test-only, runs without the check (a token copied out of one sandbox
# works from another one) and is for tests on a laptop. So no file of the staging (or a later
# production) deploy may name that value, set the setting to anything but `core`, or carry the
# old setting RUUM_RUNTIME_REQUIRE_NETWORK. Exit 0 when none does, 1 otherwise (each finding on
# its own line, file and line number).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"

check() {
  local found=0 line
  # The test-only value, in any file, in any form (YAML, env file, script, JSON).
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    printf 'the test-only caller network value: %s\n' "$line"
    found=1
  done < <(grep -rnI --exclude=runtime-network.sh -e 'none-test-only' "$@" 2>/dev/null)
  # The setting with a value other than core (NAME=value, NAME: value, name: NAME + value: ...).
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    printf 'RUUM_RUNTIME_CALLER_NETWORK is not core: %s\n' "$line"
    found=1
  done < <(grep -rnIE --exclude=runtime-network.sh \
    -e 'RUUM_RUNTIME_CALLER_NETWORK[[:space:]]*[:=][[:space:]]*["'"'"']?[^"'"'"'[:space:]]' "$@" 2>/dev/null |
    grep -vE 'RUUM_RUNTIME_CALLER_NETWORK[[:space:]]*[:=][[:space:]]*["'"'"']?core(["'"'"'[:space:]]|$)')
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    printf 'RUUM_RUNTIME_CALLER_NETWORK is not core: %s\n' "$line"
    found=1
  done < <(grep -rnIA2 --exclude=runtime-network.sh -e 'name:[[:space:]]*["'"'"']\{0,1\}RUUM_RUNTIME_CALLER_NETWORK' "$@" 2>/dev/null |
    grep -E 'value:' | grep -vE 'value:[[:space:]]*["'"'"']?core(["'"'"'[:space:]},]|$)')
  # The setting of R-3 that only refused to start; RT-GATE replaced it.
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    printf 'the old setting RUUM_RUNTIME_REQUIRE_NETWORK: %s\n' "$line"
    found=1
  done < <(grep -rnI --exclude=runtime-network.sh -e 'RUUM_RUNTIME_REQUIRE_NETWORK' "$@" 2>/dev/null)
  return "$found"
}

if [[ "${1:-}" == --self-test ]]; then
  TMP="$(mktemp -d)"
  trap 'rm -rf "$TMP"' EXIT
  failed=0
  ok() { printf 'ok   %s\n' "$*"; }
  bad() { printf 'FAIL %s\n' "$*"; failed=1; }
  # expect WANT DESCRIPTION FILE-CONTENT
  expect() {
    local want="$1" what="$2" dir
    dir="$(mktemp -d "$TMP/case.XXXX")"
    printf '%s\n' "$3" >"$dir/values.yaml"
    if check "$dir" >"$TMP/out" 2>&1; then got=0; else got=1; fi
    if [[ "$got" == "$want" ]]; then ok "$what"; else bad "$what (exit $got, want $want)"; sed 's/^/     /' "$TMP/out"; fi
  }
  expect 0 "no setting at all passes" 'image: ruum-runtime-api'
  expect 0 "the setting core passes (env file)" 'RUUM_RUNTIME_CALLER_NETWORK=core'
  expect 0 "the setting core passes (flow map)" '- { name: RUUM_RUNTIME_CALLER_NETWORK, value: core }'
  expect 0 "the setting core passes (block)" $'- name: RUUM_RUNTIME_CALLER_NETWORK\n  value: "core"'
  expect 1 "refuses the test-only value (env file)" 'RUUM_RUNTIME_CALLER_NETWORK=none-test-only'
  expect 1 "refuses the test-only value anywhere" 'callerNetwork: none-test-only'
  expect 1 "refuses another value (env file)" 'RUUM_RUNTIME_CALLER_NETWORK=off'
  expect 1 "refuses a quoted other value" 'RUUM_RUNTIME_CALLER_NETWORK: "x"'
  expect 1 "refuses another value (flow map)" '- { name: RUUM_RUNTIME_CALLER_NETWORK, value: none }'
  expect 1 "refuses another value (block)" $'- name: RUUM_RUNTIME_CALLER_NETWORK\n  value: "memory"'
  expect 1 "refuses the old setting of R-3" 'RUUM_RUNTIME_REQUIRE_NETWORK=0'
  exit "$failed"
fi

dirs=("$@")
[[ ${#dirs[@]} -gt 0 ]] || dirs=("$STG")
if check "${dirs[@]}"; then
  echo "the deploy keeps the runtime API's caller network check (no test-only value)"
  exit 0
fi
exit 1
