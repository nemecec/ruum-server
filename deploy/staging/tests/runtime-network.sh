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
# comment `# runtime-network: check` (backlog T-284). The marker counts only in a shell script
# directly in a tests/ or ops/ dir (never in a chart, a template or a values file). It allows only
# a mention that gives the setting no value, by a short list of what may follow the name: a
# comparison (`==`, `!=`), the end of a test or a command (`]]`, `]`, `&&`, `||`, `|`, `;`, a
# comment, the end of the line, after closing quotes or brackets), the literal `=core` (then a
# closing quote and a space, `)`, `>` or the end of the line) or the literal chart form
# `, value: core }`. Anything else after a mention is refused (`+=`, `:-`, `"value":"off"`, a
# word), and so is a marked line with a word that sets a variable by its name (read, declare,
# typeset, local, export, readonly, mapfile, readarray, getopts, for, let, eval, or `-v`). The
# setting forms above (env file, map key, flow map or JSON object, block) are checked as before,
# marked or not: a line in one of these forms never gets to the marker. The test-only value is
# refused anywhere (its own grep, no marker exception).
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
        # True when no mention of the setting on the line gives it a value (backlog T-284): an
        # allowlist of what may follow each mention, and no word that sets a variable by its name.
        function no_value(t,   rest, i, before, after) {
          if (t ~ /(^|[^A-Za-z0-9_-])(read|declare|typeset|local|export|readonly|mapfile|readarray|getopts|for|let|eval)([^A-Za-z0-9_-]|$)/) return 0
          if (t ~ /(^|[[:space:]])-v([[:space:]]|$)/) return 0
          rest = t
          while ((i = index(rest, "RUUM_RUNTIME_CALLER_NETWORK")) > 0) {
            before = substr(rest, 1, i - 1)
            after = substr(rest, i + length("RUUM_RUNTIME_CALLER_NETWORK"))
            rest = after
            if (before ~ /[A-Za-z0-9_]$/) return 0
            if (after ~ /^=core["'"'"']?([[:space:]]|[)>]|$)/) continue
            if (after ~ /^["'"'"']?[[:space:]]*,[[:space:]]*value:[[:space:]]*["'"'"']?core["'"'"']?[[:space:]]*}/) continue
            if (after ~ /^[]\\"'"'"')}]*[[:space:]]*(==|!=)/) continue
            if (after ~ /^[]\\"'"'"')}]*[[:space:]]*(]]|]|&&|[|][|]|[|]|;|#|$)/) continue
            return 0
          }
          return 1
        }
        # The marker counts only in a shell script directly in a tests/ or ops/ dir.
        function check_file(f) { return f ~ /(^|\/)(tests|ops)\/[^\/]+[.]sh$/ }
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
          } else if (t ~ /^[[:space:]]*(-[[:space:]]*)?\{[[:space:]]*["'"'"']?name["'"'"']?[[:space:]]*:/) {
            # A flow map or a JSON object: only the core form passes, marked or not.
            if (t ~ /^[[:space:]]*(-[[:space:]]*)?\{[[:space:]]*name:[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?[[:space:]]*,[[:space:]]*value:[[:space:]]*["'"'"']?core["'"'"']?[[:space:]]*\}[[:space:]]*(#.*)?$/) next
          } else if (t ~ /^[[:space:]]*(-[[:space:]]*)?name:[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?[[:space:]]*(#.*)?$/) {
            pending = 1; pline = NR; ptext = $0; next
          } else if (t ~ /^[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?:[[:space:]]/) {
            v = t; sub(/^[[:space:]]*["'"'"']?RUUM_RUNTIME_CALLER_NETWORK["'"'"']?:[[:space:]]*/, "", v)
            if (core(v)) next
          } else if (t ~ /^[[:space:]]*#/) {
            next
          } else if (check_file(F) && marked(t) && no_value(t)) {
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
  # expect WANT DESCRIPTION FILE-CONTENT [FILE-NAME, default values.yaml]
  expect() {
    local want="$1" what="$2" name="${4:-values.yaml}" dir
    dir="$(mktemp -d "$TMP/case.XXXX")"
    mkdir -p "$dir/$(dirname "$name")"
    printf '%s\n' "$3" >"$dir/$name"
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
  expect 0 "a marked comparison passes" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]] # runtime-network: check' tests/check.sh
  expect 0 "a marked jq filter passes" 'jq ".env[] | select(.name == \"RUUM_RUNTIME_CALLER_NETWORK\")" # runtime-network: check' tests/check.sh
  expect 0 "a marked grep of the chart form passes" "grep -qF '{ name: RUUM_RUNTIME_CALLER_NETWORK, value: core }' rt.yaml # runtime-network: check" tests/check.sh
  expect 0 "a marked fixture with the literal core passes" 'fixture "RUUM_RUNTIME_CALLER_NETWORK=core" >d-rt # runtime-network: check' tests/check.sh
  expect 1 "refuses an unmarked comparison" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]]'
  expect 1 "refuses a marker that is not at the end of the line" '[[ $RUUM_RUNTIME_CALLER_NETWORK == x ]] # runtime-network: check, and more' tests/check.sh
  expect 1 "refuses a marked setting of another value (env file)" 'RUUM_RUNTIME_CALLER_NETWORK=off # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked setting of another value (map key)" 'RUUM_RUNTIME_CALLER_NETWORK: off # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked setting of another value (block)" $'- name: RUUM_RUNTIME_CALLER_NETWORK # runtime-network: check\n  value: off' tests/check.sh
  expect 1 "refuses a marked inline setting of another value" 'env RUUM_RUNTIME_CALLER_NETWORK=off ruum-runtime-api # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked setting with spaces before =" 'RUUM_RUNTIME_CALLER_NETWORK = off # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked shell default" 'x="${RUUM_RUNTIME_CALLER_NETWORK:-off}" # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked core with more after it" 'fixture "RUUM_RUNTIME_CALLER_NETWORK=core-but-not" # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked line with a second mention that sets a value" '[[ $RUUM_RUNTIME_CALLER_NETWORK == core ]] && RUUM_RUNTIME_CALLER_NETWORK=off # runtime-network: check' tests/check.sh
  expect 1 "refuses the test-only value on a marked line" '[[ $RUUM_RUNTIME_CALLER_NETWORK == none-test-only ]] # runtime-network: check' tests/check.sh
  # The marker gives no value (review of TEST-8).
  expect 1 "refuses a marked deploy-form setting of another value" '- { name: RUUM_RUNTIME_CALLER_NETWORK, value: off } # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked JSON env entry of another value" '{"name":"RUUM_RUNTIME_CALLER_NETWORK","value":"off"} # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked JSON env entry inside a line" 'x '\''{"name":"RUUM_RUNTIME_CALLER_NETWORK","value":"off"}'\'' # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked helm --set-string of another value" 'helm upgrade x --set-string '\''env[0].name=RUUM_RUNTIME_CALLER_NETWORK,env[0].value=off'\'' # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked += append" 'RUUM_RUNTIME_CALLER_NETWORK+=off # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked printf -v" 'printf -v RUUM_RUNTIME_CALLER_NETWORK off # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked read" 'read -r RUUM_RUNTIME_CALLER_NETWORK <f # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked declare" 'declare RUUM_RUNTIME_CALLER_NETWORK=off # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked core with a path after it" 'env RUUM_RUNTIME_CALLER_NETWORK=core/x cmd # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked core with an expansion after it" 'fixture "RUUM_RUNTIME_CALLER_NETWORK=core${X}" # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked core with text after its quote" 'fixture "RUUM_RUNTIME_CALLER_NETWORK=core"x # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked core with an escaped space after it" 'fixture RUUM_RUNTIME_CALLER_NETWORK=core\ off # runtime-network: check' tests/check.sh
  expect 1 "refuses a marked longer name" 'XRUUM_RUNTIME_CALLER_NETWORK=off # runtime-network: check' tests/check.sh
  expect 0 "a marked check in an ops script passes" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]] # runtime-network: check' ops/check.sh
  expect 1 "refuses a marked check in a chart values file" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]] # runtime-network: check' charts/ruum/values.yaml
  expect 1 "refuses a marked check in a chart template" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]] # runtime-network: check' charts/ruum/templates/rt.yaml
  expect 1 "refuses a marked check in a shell script outside tests/ and ops/" '[[ "$(envof RUUM_RUNTIME_CALLER_NETWORK)" == core ]] # runtime-network: check' deploy.sh
  exit "$failed"
fi

dirs=("$@")
[[ ${#dirs[@]} -gt 0 ]] || dirs=("$STG")
if check "${dirs[@]}"; then
  echo "the deploy keeps the runtime API's caller network check (no test-only value)"
  exit 0
fi
exit 1
