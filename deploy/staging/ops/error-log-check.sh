#!/usr/bin/env bash
# The ERROR lines of ruum-server, ruum-gateway and ruum-egress since the last deploy (card ERR-1).
# status.sh --checks runs it in the tools container (tool.sh, through the admin tunnel); it reads
# only pods and pod logs in the namespace ruum, with the observer's kubeconfig (backlog O-51:
# read-only, no Secrets) when it exists, else $KUBECONFIG.
#
#   ops/error-log-check.sh                      the report; exit 1 above the threshold, 2 when
#                                               the logs cannot be read
#   ops/error-log-check.sh --summarize NAME     read log lines on stdin, print the report of one
#                                               component (the tests use it)
#
# "Since the last deploy": the logs of the current containers of each Deployment's pods (a
# rollout starts new containers), plus the previous instance of a container that restarted.
#
# Values never reach the terminal. Each ERROR line becomes its kind: the log target and the
# message template, plus the fields `code` and `kind` when they are short snake_case words (the
# error code and the error kind of a 5xx, crates/ruum-api/src/error.rs). Everything else goes:
# the time, span fields (route, method), every other field from the first `name=` on, quoted
# text, words with `@`, URLs and every word with a digit (IDs, numbers, the reference); control
# characters too. Both log formats are read: the text format (ruum-server, ruum-egress; ANSI
# colours removed) and JSON (ruum-gateway). A panic outside a request ("thread ... panicked")
# counts as kind "panic outside a request", without its message.
#
# Settings: RUUM_STAGING_ERRORS_MAX (default 10): more ERROR lines than this, in all three
# components together, fail the check. RUUM_STAGING_ERRORS_TOP (default 5): kinds shown per
# component.
set -uo pipefail
MAX="${RUUM_STAGING_ERRORS_MAX:-10}"
TOP="${RUUM_STAGING_ERRORS_TOP:-5}"
[[ "$MAX" =~ ^[0-9]{1,6}$ ]] || { echo "error-log-check: RUUM_STAGING_ERRORS_MAX must be a number" >&2; exit 2; }
[[ "$TOP" =~ ^[0-9]{1,3}$ ]] || { echo "error-log-check: RUUM_STAGING_ERRORS_TOP must be a number" >&2; exit 2; }
APPS=(ruum-server ruum-gateway ruum-egress)

# printable: drops control characters (ESC included) from stdin.
printable() { LC_ALL=C tr -d '\000-\010\013-\037\177'; }

# The kind of each ERROR line on stdin, one per line (jq; the regexes are Oniguruma).
kinds() {
  jq -R -r '
    def clean: gsub("\u001b\\[[0-9;]*m"; "") | gsub("[[:cntrl:]]"; " ");
    def word: if type == "string" and test("^[a-z_]{1,40}$") then . else null end;
    def scrubbed:
      gsub("\"([^\"\\\\]|\\\\.)*\"?"; "\"…\"")
      | gsub("[a-zA-Z][a-zA-Z0-9+.-]*://\\S*"; "<url>")
      | gsub("\\S*@\\S*"; "<redacted>")
      | gsub("\\S*[0-9]\\S*"; "N")
      | gsub("\\s+"; " ") | sub("^ "; "") | sub(" $"; "")
      | if length > 100 then .[0:100] + "…" else . end;
    def kind($target; $msg; $code; $kind):
      ($target | clean | scrubbed) + ": " + ($msg | clean | scrubbed)
      + (if $code then " code=" + $code else "" end)
      + (if $kind then " kind=" + $kind else "" end);
    gsub("\u001b\\[[0-9;]*m"; "")
    | if startswith("{") then
        (try fromjson catch null) as $j
        | select($j != null and ($j | type) == "object" and ($j.level // "") == "ERROR")
        | kind(($j.target // "?") | tostring; ($j.fields.message // "") | tostring;
               ($j.fields.code | word); ($j.fields.kind | word))
      elif test("^thread .* panicked") then
        "panic outside a request"
      else
        capture("^\\S*\\s*ERROR\\s+(?:[A-Za-z_]\\w*\\{(?:[^{}]|\\{[^{}]*\\})*\\}:\\s)*(?<target>[A-Za-z_]\\w*(?:::\\w+)*):\\s(?<rest>.*)$")
        | (.rest | capture("(?:^|\\s)code=\"?(?<v>[a-z_]{1,40})\"?(?:\\s|$)").v // null) as $code
        | (.rest | capture("(?:^|\\s)kind=\"?(?<v>[a-z_]{1,40})\"?(?:\\s|$)").v // null) as $kind
        | kind(.target; .rest | sub("\\s+[A-Za-z_][\\w.]*=.*$"; ""); $code; $kind)
      end' | printable
}

# summarize NAME: the report of one component from its log lines on stdin; the last line of the
# output is "COUNT <n>".
summarize() {
  local name="$1" k n
  k="$(kinds)"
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
  printf 'COUNT %s\n' "$n"
}

if [[ "${1:-}" == --summarize ]]; then
  [[ "${2:-}" =~ ^[a-z][a-z0-9-]{0,40}$ ]] || { echo "usage: error-log-check.sh --summarize NAME" >&2; exit 2; }
  summarize "$2"
  exit 0
fi

kc=()
obs="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}/observer.kubeconfig"
[[ -s "$obs" ]] && kc=(--kubeconfig "$obs")
k() { kubectl ${kc[@]+"${kc[@]}"} -n ruum "$@"; }

echo "== Errors since the last deploy (card ERR-1: ERROR lines per kind, values removed)"
total=0 unreadable=0
for app in "${APPS[@]}"; do
  if ! pods="$(k get pods -l "app=$app" -o json 2>/dev/null)"; then
    echo "  $app: FAIL the pods could not be listed"
    unreadable=1
    continue
  fi
  # NAME START CONTAINER:RESTARTS... per pod; only checked values (DNS names, RFC 3339 times).
  rows="$(printf '%s' "$pods" | jq -r '.items[]
    | select((.metadata.name // "") | test("^[a-z0-9][a-z0-9.-]{0,252}$"))
    | [ .metadata.name,
        ((.status.startTime // "") | if test("^[0-9TZ:.-]{1,40}$") then . else "?" end),
        ((.status.containerStatuses // [])[]
          | select((.name // "") | test("^[a-z0-9][a-z0-9-]{0,62}$"))
          | "\(.name):\(.restartCount // 0 | tostring)") ] | join(" ")' 2>/dev/null)"
  if [[ -z "$rows" ]]; then
    echo "  $app: no pods"
    continue
  fi
  since="$(printf '%s\n' "$rows" | awk '{ print $2 }' | sort | head -n 1)"
  restarts=0
  out="$(
    while read -r pod _ containers; do
      k logs "$pod" --all-containers=true 2>/dev/null || echo "__UNREADABLE__"
      for c in $containers; do
        r="${c##*:}"
        if [[ "$r" =~ ^[0-9]+$ && "$r" -gt 0 ]]; then
          k logs "$pod" -c "${c%%:*}" --previous 2>/dev/null || true
        fi
      done
    done <<<"$rows"
  )"
  for c in $(printf '%s\n' "$rows" | cut -d' ' -f3-); do
    r="${c##*:}"
    [[ "$r" =~ ^[0-9]+$ ]] && restarts=$((restarts + r))
  done
  if [[ "$out" == *__UNREADABLE__* ]]; then
    echo "  $app: FAIL the logs of a pod could not be read"
    unreadable=1
  fi
  pods_n="$(printf '%s\n' "$rows" | wc -l | tr -d ' ')"
  report="$(printf '%s\n' "$out" | grep -v '^__UNREADABLE__$' | summarize "$app")"
  n="$(printf '%s\n' "$report" | sed -n 's/^COUNT //p')"
  printf '%s\n' "$report" | sed '/^COUNT /d' |
    sed "1s|\$| ($pods_n pods since $since, $restarts restarts)|"
  total=$((total + ${n:-0}))
done
if [[ $unreadable == 1 ]]; then
  echo "  FAIL: some logs could not be read ($total ERROR lines in what was read)"
  exit 2
fi
if [[ $total -gt $MAX ]]; then
  echo "  FAIL: $total ERROR lines since the last deploy (threshold $MAX, RUUM_STAGING_ERRORS_MAX)"
  exit 1
fi
echo "  PASS: $total ERROR lines since the last deploy (threshold $MAX)"
