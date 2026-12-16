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
#
# A check (a test, an ops script) may name the setting plainly on a line that ends with the marker
# comment `# runtime-network: check` (backlog T-284). The marker allows only a mention that gives
# the setting no value: a comparison, a grep, a jq filter. On a marked line every mention must be
# followed by neither `=` (except the literal `=core` or a comparison `==`) nor `:`; the setting
# forms above are checked as before, marked or not, and the test-only value is refused anywhere.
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
  # Every mention of the setting must give it the literal value core, in one of these forms:
  # NAME=core (env file), NAME: core (map key), { name: NAME, value: core } (flow map), or
  # name: NAME with value: core on the next line (block). Any other form is refused, also an
  # indirection such as valueFrom (a Secret or ConfigMap could hold another value; Kimi review
  # of RT-GATE, finding 5).
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    printf 'RUUM_RUNTIME_CALLER_NETWORK is not the literal core: %s\n' "$line"
    found=1
  done < <(grep -rlI --exclude=runtime-network.sh -e 'RUUM_RUNTIME_CALLER_NETWORK' "$@" 2>/dev/null |
    while IFS= read -r f; do
      awk -v F="$f" '
        function core(v) { return v ~ /^["'"'"']?core["'"'"']?[[:space:]]*(#.*)?$/ }
        function marked(t) { return t ~ /#[[:space:]]*runtime-network:[[:space:]]*check[[:space:]]*$/ }
        # True when no mention of the setting on the line gives it a value (backlog T-284).
        function no_value(t,   rest, i, after) {
          rest = t
          while ((i = index(rest, "RUUM_RUNTIME_CALLER_NETWORK")) > 0) {
            after = substr(rest, i + length("RUUM_RUNTIME_CALLER_NETWORK"))
            if (after ~ /^=core([^A-Za-z0-9_.-]|$)/) { rest = after; continue }
            if (after ~ /^["'"'"']?[[:space:]]*(=[^=]|=$|:)/) return 0
            rest = after
          }
          return 1
        }
        pending {
          if ($0 ~ /^[[:space:]]*$/) next
          v = $0
          if (sub(/^[[:space:]]*value:[[:space:]]*/, "", v) && core(v)) { pending = 0; next }
          print F ":" pline ": " ptext " (then: " $0 ")"; pending = 0
        }
        /RUUM_RUNTIME_CALLER_NETWORK/ {
          t = $0
          if (t ~ /^[[:space:]]*(export[[:space:]]+)?RUUM_RUNTIME_CALLER_NETWORK=/) {
            v = t; sub(/^[[:space:]]*(export[[:space:]]+)?RUUM_RUNTIME_CALLER_NETWORK=/, "", v)
            if (core(v)) next
          } else if (t ~ /^[[:space:]]*(-[[:space:]]*)?\{[[:space:]]*name:[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?[[:space:]]*,[[:space:]]*value:[[:space:]]*["'"'"']?core["'"'"']?[[:space:]]*\}[[:space:]]*(#.*)?$/) {
            next
          } else if (t ~ /^[[:space:]]*(-[[:space:]]*)?name:[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?[[:space:]]*(#.*)?$/) {
            pending = 1; pline = NR; ptext = $0; next
          } else if (t ~ /^[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?:[[:space:]]/) {
            v = t; sub(/^[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?:[[:space:]]*/, "", v)
            if (core(v)) next
          } else if (t ~ /^[[:space:]]*#/) {
            next
          } else if (marked(t) && no_value(t)) {
            next
          }
          print F ":" NR ": " t
        }
        END { if (pending) print F ":" pline ": " ptext " (no value: core after it)" }
      ' "$f"
    done)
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
  expect 1 "refuses a value from a Secret" $'- name: RUUM_RUNTIME_CALLER_NETWORK\n  valueFrom:\n    secretKeyRef: { name: runtime-settings, key: caller-network }'
  expect 1 "refuses a value from a ConfigMap (flow map)" '- { name: RUUM_RUNTIME_CALLER_NETWORK, valueFrom: { configMapKeyRef: { name: x, key: y } } }'
  expect 1 "refuses a template value" '- { name: RUUM_RUNTIME_CALLER_NETWORK, value: {{ .Values.net }} }'
  expect 1 "refuses a shell default" 'RUUM_RUNTIME_CALLER_NETWORK=${NET:-core}'
  expect 1 "refuses the name with no value after it" '- name: RUUM_RUNTIME_CALLER_NETWORK'
  expect 1 "refuses core with more after it" 'RUUM_RUNTIME_CALLER_NETWORK=core-but-not'
  expect 0 "a comment that names the setting passes" '# RUUM_RUNTIME_CALLER_NETWORK must be core'
  # The marker of a check (backlog T-284).
  expect 0 "a marked comparison passes" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]] # runtime-network: check'
  expect 0 "a marked jq filter passes" 'jq ".env[] | select(.name == \"RUUM_RUNTIME_CALLER_NETWORK\")" # runtime-network: check'
  expect 0 "a marked grep of the chart form passes" "grep -qF '{ name: RUUM_RUNTIME_CALLER_NETWORK, value: core }' rt.yaml # runtime-network: check"
  expect 0 "a marked fixture with the literal core passes" 'fixture "RUUM_RUNTIME_CALLER_NETWORK=core" >d-rt # runtime-network: check'
  expect 1 "refuses an unmarked comparison" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]]'
  expect 1 "refuses a marker that is not at the end of the line" '[[ $RUUM_RUNTIME_CALLER_NETWORK == x ]] # runtime-network: check, and more'
  expect 1 "refuses a marked setting of another value (env file)" 'RUUM_RUNTIME_CALLER_NETWORK=off # runtime-network: check'
  expect 1 "refuses a marked setting of another value (map key)" 'RUUM_RUNTIME_CALLER_NETWORK: off # runtime-network: check'
  expect 1 "refuses a marked setting of another value (block)" $'- name: RUUM_RUNTIME_CALLER_NETWORK # runtime-network: check\n  value: off'
  expect 1 "refuses a marked inline setting of another value" 'env RUUM_RUNTIME_CALLER_NETWORK=off ruum-runtime-api # runtime-network: check'
  expect 1 "refuses a marked setting with spaces before =" 'RUUM_RUNTIME_CALLER_NETWORK = off # runtime-network: check'
  expect 1 "refuses a marked shell default" 'x="${RUUM_RUNTIME_CALLER_NETWORK:-off}" # runtime-network: check'
  expect 1 "refuses a marked core with more after it" 'fixture "RUUM_RUNTIME_CALLER_NETWORK=core-but-not" # runtime-network: check'
  expect 1 "refuses a marked line with a second mention that sets a value" '[[ $RUUM_RUNTIME_CALLER_NETWORK == core ]] && RUUM_RUNTIME_CALLER_NETWORK=off # runtime-network: check'
  expect 1 "refuses the test-only value on a marked line" '[[ $RUUM_RUNTIME_CALLER_NETWORK == none-test-only ]] # runtime-network: check'
  exit "$failed"
fi

dirs=("$@")
[[ ${#dirs[@]} -gt 0 ]] || dirs=("$STG")
if check "${dirs[@]}"; then
  echo "the deploy keeps the runtime API's caller network check (no test-only value)"
  exit 0
fi
exit 1
