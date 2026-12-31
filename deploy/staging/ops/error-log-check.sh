#!/usr/bin/env bash
# The ERROR lines of ruum-server, ruum-gateway and ruum-egress since the last deploy (card ERR-1).
# status.sh --checks runs it in the tools container (tool.sh, through the admin tunnel). It reads
# only pods and pod logs in the namespace ruum, and only with the observer's kubeconfig (backlog
# O-51: read-only, no Secrets); without that file it stops (exit 2) and never falls back to the
# admin kubeconfig.
#
#   ops/error-log-check.sh                      the report; exit 1 above the threshold, 2 when
#                                               something could not be read
#   ops/error-log-check.sh --summarize NAME     read log lines on stdin, print the report of one
#                                               component (the tests use it); exit 2 when the
#                                               lines could not be read
#
# "Since the last deploy": the logs of the current containers of each Deployment's pods (a
# rollout starts new containers), plus the previous instance of a container that restarted.
#
# No value reaches the terminal. Each ERROR line becomes its kind: the log target (a module path),
# the message only when it is a message template of the code (a string literal without
# placeholders inside an error!/warn! call of a .rs file under crates/, outside tests/ folders;
# else "unclassified message"), and the fields `code` and
# `kind` only when they are an error code of the contract (ErrorCode) or an error kind of
# crates/ruum-api/src/error.rs. Times, spans, every other field and any message built at run
# time are dropped. Both log formats are read: the text format (ruum-server, ruum-egress; ANSI
# colours removed) and JSON (ruum-gateway). A panic outside a request ("thread ... panicked")
# counts as "panic outside a request", without its message. Any other line that has ERROR in it
# (broken JSON, no known format, a broken colour code) counts as "unparsable ERROR line", never
# as nothing (also JSON without a known level and "error" in any case: {"severity":"ERROR"},
# {"level":"error"}); only a text or JSON line of
# another level (TRACE, DEBUG, INFO, WARN) is skipped.
#
# The alarms (ALARMS below) are messages that the platform writes only while a person has to look: one
# such line fails the check, whatever the threshold. The rule names them word for word, and the test
# finds them in the code.
#
# Fails closed: a failed kubectl call, an unreadable pod list, a log over the size limit (it may
# be cut) or a jq failure is exit 2, never a count of zero.
#
# Settings: RUUM_STAGING_ERRORS_MAX (default 10): more ERROR lines than this, in all three
# components together, fail the check. RUUM_STAGING_ERRORS_TOP (default 5): kinds per component.
# RUUM_STAGING_ERRORS_LIMIT (default 52428800): bytes read per container log.
# RUUM_STAGING_ERRORS_TEMPLATES: a file of message templates, one per line, instead of the
# literals of crates/ (the tests use it).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
MAX="${RUUM_STAGING_ERRORS_MAX:-10}"
TOP="${RUUM_STAGING_ERRORS_TOP:-5}"
LIMIT="${RUUM_STAGING_ERRORS_LIMIT:-52428800}"
for v in MAX TOP LIMIT; do
  [[ "${!v}" =~ ^[0-9]{1,10}$ ]] || { echo "error-log-check: RUUM_STAGING_ERRORS_$v must be a number" >&2; exit 2; }
done
# crates/ruum-core/src/providers/deliveries.rs (report_waiting).
ALARMS=(
  "a purge waits too long"
  "a hook was tried many times"
)
APPS=(ruum-server ruum-gateway ruum-egress)
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# printable: drops control characters (ESC included) from stdin.
printable() { LC_ALL=C tr -d '\000-\010\013-\037\177'; }

# The message templates: string literals of the code, without placeholders or escapes.
TEMPLATES="${RUUM_STAGING_ERRORS_TEMPLATES:-}"
if [[ -z "$TEMPLATES" ]]; then
  TEMPLATES="$TMP/templates"
  # Only the text inside an error!/warn! call (from the macro to the line with ");"), not in
  # tests/ folders: a literal elsewhere (test data) is no template.
  find "$ROOT/crates" -name '*.rs' -type f ! -path '*/tests/*' -exec cat {} + 2>/dev/null |
    awk '/(error|warn)!\(/ { on = 1 } on { print } on && /\);/ { on = 0 }' |
    grep -oE '"[A-Za-z][^"\\{}]{2,119}"' | sed -e 's/^"//' -e 's/"$//' | sort -u >"$TEMPLATES"
fi
[[ -s "$TEMPLATES" ]] || { echo "error-log-check: no message templates (crates/ not found)" >&2; exit 2; }

# The values of `code` that are printed: the error codes of the contract (ErrorCode); of `kind`:
# the error kinds of crates/ruum-api/src/error.rs. Any other value is dropped.
CODES="${RUUM_STAGING_ERRORS_CODES:-}"
if [[ -z "$CODES" ]]; then
  CODES="$TMP/codes"
  awk '/^    ErrorCode:/ { on = 1; next } on && /^    [A-Za-z]/ { on = 0 } on && /^        - [a-z_]+$/ { print $2 }' \
    "$ROOT/contracts/openapi.yaml" >"$CODES" 2>/dev/null
fi
[[ -s "$CODES" ]] || { echo "error-log-check: no error codes (contracts/openapi.yaml not found)" >&2; exit 2; }

# The kind of each ERROR line on stdin, one per line (jq; the regexes are Oniguruma). Exit status
# non-zero when jq fails.
kinds() {
  jq -R -r --rawfile tpl "$TEMPLATES" --rawfile codes "$CODES" '
    def known($set): if type == "string" and ($set[.] // false) then . else null end;
    def target: if type == "string" and length <= 100 and test("^[A-Za-z_][A-Za-z0-9_]*(::[A-Za-z0-9_]+)*$") then . else "?" end;
    def kind($t; $m; $code; $kind; $T):
      ($t | target) + ": "
      + (if ($m | type) == "string" and ($T[$m] // false) then $m else "unclassified message" end)
      + (if $code then " code=" + $code else "" end)
      + (if $kind then " kind=" + $kind else "" end);
    def set: split("\n") | map(select(length > 0) | {key: ., value: true}) | from_entries;
    ($tpl | set) as $T
    | ($codes | set) as $C
    | ({database: true, object_store: true, internal: true, panic: true, unhandled: true, api: true}) as $K
    | . as $line
    | try (
        gsub("\u001b\\[[0-9;]*m"; "")
        | sub("^\\s+"; "")
        | if startswith("{") then
            . as $c
            | fromjson
            | if type == "object" and .level == "ERROR" then
                (if (.fields | type) == "object" then .fields else {} end) as $f
                | kind(.target; $f.message; ($f.code | known($C)); ($f.kind | known($K)); $T)
              elif type == "object" and (.level | IN("TRACE", "DEBUG", "INFO", "WARN")) then
                empty
              elif ($c | test("error"; "i")) then
                "unparsable ERROR line"
              else
                empty
              end
          elif test("^thread .* panicked") then
            "panic outside a request"
          elif test("^\\S*\\s*ERROR\\s") then
            ([capture("^\\S*\\s*ERROR\\s+(?:[A-Za-z_]\\w*\\{(?:[^{}]|\\{[^{}]*\\})*\\}:\\s)*(?<target>[A-Za-z_]\\w*(?:::\\w+)*):\\s(?<rest>.*)$")]
             | .[0] // {target: "?", rest: ""})
            | ([.rest | capture("(?:^|\\s)code=\"?(?<v>[a-z_]{1,40})\"?(?:\\s|$)")] | .[0].v // null | known($C)) as $code
            | ([.rest | capture("(?:^|\\s)kind=\"?(?<v>[a-z_]{1,40})\"?(?:\\s|$)")] | .[0].v // null | known($K)) as $kind
            | kind(.target; .rest | sub("\\s+[A-Za-z_][\\w.]*=.*$"; ""); $code; $kind; $T)
          elif test("^\\S*\\s*(TRACE|DEBUG|INFO|WARN)\\s") then
            empty
          elif test("ERROR") then
            "unparsable ERROR line"
          else
            empty
          end
      ) catch (if ($line | test("ERROR")) then "unparsable ERROR line" else empty end)' | printable
}

# summarize NAME: the report of one component from its log lines on stdin, with a line
# "ALARM <message>" for each alarm in it; the last line of the output is "COUNT <n>", or "COUNT ERR"
# when the lines could not be read.
summarize() {
  local name="$1" k n a
  if ! k="$(kinds)"; then
    printf '  %s: FAIL the log lines could not be read (jq)\n' "$name"
    printf 'COUNT ERR\n'
    return 0
  fi
  if [[ -z "$k" ]]; then
    n=0
  else
    n="$(printf '%s\n' "$k" | wc -l | tr -d ' ')"
  fi
  printf '  %s: %s ERROR lines\n' "$name" "$n"
  if [[ "$n" -gt 0 ]]; then
    printf '%s\n' "$k" | sort | uniq -c | sort -rn -k1,1 | head -n "$TOP" |
      awk '{ c = $1; $1 = ""; sub(/^ /, ""); printf "    %6d  %s\n", c, $0 }'
  fi
  for a in "${ALARMS[@]}"; do
    if [[ $'\n'"$k"$'\n' == *": $a"$'\n'* ]]; then
      printf '    ALARM %s\n' "$a"
    fi
  done
  printf 'COUNT %s\n' "$n"
}

if [[ "${1:-}" == --summarize ]]; then
  [[ "${2:-}" =~ ^[a-z][a-z0-9-]{0,40}$ ]] || { echo "usage: error-log-check.sh --summarize NAME" >&2; exit 2; }
  out="$(summarize "$2")"
  printf '%s\n' "$out"
  # A log that could not be read is no pass, in this mode too (Kimi review 5, finding 4).
  [[ "${out##*$'\n'}" == "COUNT ERR" ]] && exit 2
  exit 0
fi

echo "== Errors since the last deploy (card ERR-1: ERROR lines per kind, values removed)"
obs="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}/observer.kubeconfig"
if [[ ! -s "$obs" ]]; then
  echo "  FAIL: no observer kubeconfig ($obs; the platform step writes it, backlog O-51)"
  exit 2
fi
k() { kubectl --kubeconfig "$obs" --request-timeout=60s -n ruum "$@"; }

# fetch FILE ARGS...: one container log into FILE, at most LIMIT bytes; non-zero when the read
# failed or reached the limit (the log may be cut).
fetch() {
  local file="$1" size
  shift
  k logs "$@" --limit-bytes="$LIMIT" >"$file" 2>/dev/null || return 1
  size="$(wc -c <"$file" | tr -d ' ')"
  [[ "$size" -lt "$LIMIT" ]]
}

total=0 unreadable=0 alarms=0
for app in "${APPS[@]}"; do
  if ! k get pods -l "app=$app" -o json >"$TMP/pods.json" 2>/dev/null; then
    echo "  $app: FAIL the pods could not be listed"
    unreadable=1
    continue
  fi
  # Every pod must have a checked name and well-formed container statuses; only an empty list
  # means "no pods".
  if ! jq -e '(.items | type == "array") and all(.items[];
      (.metadata.name // "" | test("^[a-z0-9][a-z0-9.-]{0,252}$"))
      and ((.status.containerStatuses // []) | type == "array")
      and all((.status.containerStatuses // [])[];
        (.name // "" | test("^[a-z0-9][a-z0-9-]{0,62}$"))
        and (.restartCount | type == "number" and . >= 0 and . == floor and . < 1000000)))' \
    "$TMP/pods.json" >/dev/null 2>&1; then
    echo "  $app: FAIL the pod list could not be read"
    unreadable=1
    continue
  fi
  # NAME START CONTAINER:RESTARTS... per pod; only checked values (DNS names, RFC 3339 times).
  if ! rows="$(jq -r '.items[]
    | select((.metadata.name // "") | test("^[a-z0-9][a-z0-9.-]{0,252}$"))
    | [ .metadata.name,
        ((.status.startTime // "") | if test("^[0-9TZ:.-]{1,40}$") then . else "?" end),
        ((.status.containerStatuses // [])[]
          | select((.name // "") | test("^[a-z0-9][a-z0-9-]{0,62}$"))
          | "\(.name):\(.restartCount | tostring)") ] | join(" ")' "$TMP/pods.json" 2>/dev/null)"; then
    echo "  $app: FAIL the pod list could not be read"
    unreadable=1
    continue
  fi
  if [[ -z "$rows" ]]; then
    echo "  $app: no pods"
    continue
  fi
  since="$(printf '%s\n' "$rows" | awk '{ print $2 }' | sort | head -n 1)"
  restarts=0 failed_read=0 pods_n=0
  : >"$TMP/all.log"
  while read -r pod _ containers; do
    pods_n=$((pods_n + 1))
    if fetch "$TMP/cur.log" "$pod" --all-containers=true; then
      cat "$TMP/cur.log" >>"$TMP/all.log"
    else
      failed_read=1
    fi
    for c in $containers; do
      r="${c##*:}"
      if ! [[ "$r" =~ ^[0-9]{1,6}$ ]]; then
        failed_read=1
        continue
      fi
      restarts=$((restarts + r))
      if [[ "$r" -gt 0 ]]; then
        if fetch "$TMP/prev.log" "$pod" -c "${c%%:*}" --previous; then
          cat "$TMP/prev.log" >>"$TMP/all.log"
        else
          failed_read=1
        fi
      fi
    done
  done <<<"$rows"
  if [[ $failed_read == 1 ]]; then
    echo "  $app: FAIL the log of a pod could not be read in full (failed, or over $LIMIT bytes)"
    unreadable=1
  fi
  report="$(summarize "$app" <"$TMP/all.log")"
  n="$(printf '%s\n' "$report" | sed -n 's/^COUNT //p')"
  if ! [[ "$n" =~ ^[0-9]+$ ]]; then
    unreadable=1
    n=0
  fi
  printf '%s\n' "$report" | sed '/^COUNT /d' |
    sed "1s|\$| ($pods_n pods since $since, $restarts restarts)|"
  total=$((total + n))
  ! grep -q '^    ALARM ' <<<"$report" || alarms=1
done
if [[ $unreadable == 1 ]]; then
  echo "  FAIL: some logs could not be read ($total ERROR lines in what was read)"
  exit 2
fi
if [[ $alarms == 1 ]]; then
  echo "  FAIL: an alarm since the last deploy (ALARM above; docs/STEP3.md, card PROVSAFE)"
  exit 1
fi
if [[ $total -gt $MAX ]]; then
  echo "  FAIL: $total ERROR lines since the last deploy (threshold $MAX, RUUM_STAGING_ERRORS_MAX)"
  exit 1
fi
echo "  PASS: $total ERROR lines since the last deploy (threshold $MAX)"
