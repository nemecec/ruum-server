#!/usr/bin/env bash
# A report request through the staging edge reaches the gateway with a usable X-Forwarded-For
# (card REPORT-6, backlog T-348). In the tools container:
#
#   deploy/staging/tool.sh env RUUM_REPORT_HOST=<host of a public, approved, live app> \
#     bash deploy/staging/ops/report-edge-check.sh
#
# (or STG_SMOKE_REPORT_HOST in secrets.env). An anonymous report request counts in the bucket of
# its client address. The gateway takes that address from the X-Forwarded-For of the edge; when
# the edge sends none that it can read, every anonymous client shares the edge's own address, and
# the gateway logs a warning (crates/ruum-gateway/src/reports/address.rs, PROXY_WARNING).
#
# 1. One real handoff through the public edge (https://<host>/.ruum/v1/reports/handoff) answers
#    302 to https://<platform>/report/callback with a code and this request's state: the gateway gives a code only after
#    it counted the request in the address bucket.
# 2. The log of every ruum-gateway pod (the current container, and the previous one of a
#    container that restarted) is read after that request, and the warning is not in it. The
#    warning comes at most once a minute per replica, so the whole log counts, not only the lines
#    since the request: a warning that this request would have caused can only be missing when an
#    earlier one is there. Each log must still have the line the gateway writes when it starts: a
#    log that Kubernetes rotated has lost its first lines, and maybe the warning, so it fails.
#    The pods and their restarts must be the same before the request and after the last read.
#
# So any report request without a usable header since the pods started fails the check.
# ops/report-replicas-check.sh talks to the pods without the edge and sends the header itself.
# What it does not prove: that the address is the client's own and not another one that the edge
# made up (the gateway logs no address).
#
# It reads pods and logs with the observer's kubeconfig only (backlog O-51), files no report and
# prints no state, no code and no log line. The code is never redeemed and ends after 60 s. A
# cluster read that keeps failing is an ERROR line (ops/kube-read.sh, card OPS-8), exit 2; a
# FAIL is exit 1; no report host: SKIP, exit 0. status.sh --checks runs it, and release.sh stops
# on a FAIL, on an ERROR and without the success line. tests/report-edge.sh tests it offline.
#
# Settings: RUUM_STAGING_PUBLIC (the platform host, default staging.ruum.space);
# RUUM_REPORT_LOG_WAIT (seconds between the request and the reads, default 3).
set -uo pipefail
PUBLIC="${RUUM_STAGING_PUBLIC:-staging.ruum.space}"
SECRETS="${RUUM_SECRETS_FILE:-$HOME/.config/ruum/secrets.env}"
LOG_WAIT="${RUUM_REPORT_LOG_WAIT:-3}"
# The first words of PROXY_WARNING; tests/report-edge.sh compares them with the code.
WARNING='a report request came from a local proxy without a usable X-Forwarded-For'
# The gateway's first log line (crates/ruum-gateway/src/main.rs), also compared by the test.
STARTED='the app gateway listens'
LIMIT=52428800
secret() { grep -E "^$1=" "$SECRETS" 2>/dev/null | tail -n 1 | cut -d= -f2- || true; }
HOST="${RUUM_REPORT_HOST:-$(secret STG_SMOKE_REPORT_HOST)}"
failed=0 readerr=0
pass() { printf 'PASS %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*"; failed=1; }

if [[ -z "$HOST" ]]; then
  echo "SKIP report edge: no RUUM_REPORT_HOST (STG_SMOKE_REPORT_HOST), the host of a public live app"
  exit 0
fi
if [[ ! "$HOST" =~ ^[a-z0-9.-]+$ || ! "$PUBLIC" =~ ^[a-z0-9.-]+$ || ! "$LOG_WAIT" =~ ^[0-9]{1,3}$ ]]; then
  echo "FAIL report edge: a host is not a plain DNS name, or RUUM_REPORT_LOG_WAIT is no number" >&2
  exit 64
fi
obs="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}/observer.kubeconfig"
if [[ ! -s "$obs" ]]; then
  fail "report edge: no observer kubeconfig ($obs; the platform step writes it, backlog O-51)"
  exit 1
fi
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
WORK="$(mktemp -d)" || exit 1
trap 'rm -rf "$WORK"; kread_cleanup' EXIT
unread() { printf 'ERROR %s (a cluster read, not a check result)\n' "$*"; readerr=1; }
finish() {
  if [[ $failed != 0 ]]; then echo "report edge: FAILED"; exit 1
  elif [[ $readerr != 0 ]]; then echo "report edge: INCOMPLETE (a cluster read failed, not a check result: run it again)"; exit 2
  fi
  echo "report edge: all checks passed"
  exit 0
}
k() { kubectl --kubeconfig "$obs" --request-timeout=60s -n ruum "$@"; }

# pods FILE: "<pod> <uid> <container>:<restarts>..." per gateway pod, sorted. Only checked values.
# Exit 1: the read failed. Exit 3: the answer has another shape.
pods() {
  kread --nonempty k get pods -l app=ruum-gateway -o json >"$WORK/pods.json" || return 1
  jq -er 'if (.items | type) == "array" and all(.items[];
        (.metadata.name // "" | test("^[a-z0-9][a-z0-9.-]{0,252}$"))
        and (.metadata.uid // "" | test("^[0-9a-f-]{36}$"))
        and ((.status.containerStatuses | type) == "array") and (.status.containerStatuses | length > 0)
        and all(.status.containerStatuses[];
          (.name // "" | test("^[a-z0-9][a-z0-9-]{0,62}$"))
          and (.restartCount | type == "number" and . >= 0 and . == floor and . < 1000000)))
      then [.items[] | "\(.metadata.name) \(.metadata.uid) "
          + ([.status.containerStatuses[] | "\(.name):\(.restartCount)"] | join(" "))] | sort | .[]
      else error("shape") end' "$WORK/pods.json" >"$1" 2>/dev/null || return 3
}
# list FILE: pods with its messages.
list() {
  local rc=0
  pods "$1" || rc=$?
  case $rc in
    0) return 0 ;;
    1) unread "report edge: could not list the ruum-gateway pods: $(kread_err)" ;;
    *) fail "report edge: no ruum-gateway pod with a started container, or a pod list of another shape" ;;
  esac
  return 1
}

list "$WORK/before" || finish

# 1. The handoff through the edge. The same CA rule as ops/smoke.sh.
issuer="$(echo | openssl s_client -connect "$HOST:443" -servername "$HOST" 2>/dev/null | openssl x509 -noout -issuer 2>/dev/null || true)"
K=()
case "$issuer" in *STAGING* | *"Fake LE"*) K=(-k) ;; esac
declare +x state loc
state="$(openssl rand -hex 24)"
status="$(printf 'url = "https://%s/.ruum/v1/reports/handoff?state=%s"\nheader = "Sec-Fetch-Mode: navigate"\nheader = "Sec-Fetch-Dest: document"\n' "$HOST" "$state" |
  curl -s ${K[@]+"${K[@]}"} -o /dev/null -D "$WORK/h" -w '%{http_code}' --max-time 30 -K -)" || status=000
[[ "$status" =~ ^[0-9]{3}$ ]] || status=000
# Exactly one Location, with a code and the state of this request: only the gateway's answer to it.
loc="$(tr -d '\r' <"$WORK/h" | sed -n 's/^[Ll][Oo][Cc][Aa][Tt][Ii][Oo][Nn]: *//p')"
if [[ "$status" == 302 && "$loc" =~ ^https://([a-z0-9.-]+)/report/callback\?code=[A-Za-z0-9_-]+\&state=([0-9a-f]+)$ &&
  "${BASH_REMATCH[1]}" == "$PUBLIC" && "${BASH_REMATCH[2]}" == "$state" ]]; then
  pass "report edge: a handoff through the edge reaches the gateway and is counted (302 with a code)"
else
  fail "report edge: a handoff through the edge answered $status (want 302 to https://$PUBLIC/report/callback with a code and the request's state; 429: too many handoffs of this address in an hour)"
fi

# 2. The warning in the gateway's logs.
sleep "$LOG_WAIT"
list "$WORK/after" || finish
if ! cmp -s "$WORK/before" "$WORK/after"; then
  fail "report edge: the ruum-gateway pods changed during the check (a rollout or a restart); run it again when they are stable"
fi

# scan WHAT LOGS-ARGS...: one container log. It must have the gateway's start line (else it is
# rotated or another log, and proves nothing) and not the warning.
logs=0
scan() {
  local what="$1" n size
  shift
  if ! kread --nonempty k logs "$@" --limit-bytes="$LIMIT" >"$WORK/log"; then
    unread "report edge: could not read the log of $what: $(kread_err)"
    return
  fi
  size="$(wc -c <"$WORK/log" | tr -d ' ')"
  if [[ "$size" -ge "$LIMIT" ]]; then
    fail "report edge: the log of $what is over $LIMIT bytes and may be cut"
    return
  fi
  # "<start lines> <warnings>". A line that is no JSON but has the text counts too.
  if ! n="$(jq -R -r -n --arg w "$WARNING" --arg s "$STARTED" '
      reduce inputs as $l ([0, 0]; ($l | try fromjson catch null) as $j
        | if ($j | type) == "object" then
            (if ($j.fields | type) == "object" and ($j.fields.message | type) == "string"
              then $j.fields.message else "" end) as $m
            | if $j.target == "ruum_gateway" and $m == $s then .[0] += 1
              elif $j.target == "ruum::gateway" and ($m | startswith($w)) then .[1] += 1
              else . end
          elif ($l | contains($w)) then .[1] += 1
          else . end)
      | "\(.[0]) \(.[1])"' "$WORK/log" 2>/dev/null)" || ! [[ "$n" =~ ^[0-9]+\ [0-9]+$ ]]; then
    fail "report edge: the log of $what could not be parsed (jq)"
    return
  fi
  if [[ "${n#* }" != 0 ]]; then
    fail "report edge: $what logged ${n#* } times that a report request came without a usable X-Forwarded-For: anonymous reporters share one address bucket"
  elif [[ "${n% *}" == 0 ]]; then
    fail "report edge: the log of $what does not have the gateway's start line (rotated, or not a gateway log), so it cannot prove that no warning was logged"
  else
    logs=$((logs + 1))
  fi
}
while read -r pod _ containers; do
  for c in $containers; do
    scan "$pod" "$pod" -c "${c%%:*}"
    [[ "${c##*:}" == 0 ]] || scan "$pod before its restart" "$pod" -c "${c%%:*}" --previous
    # Kubernetes keeps only one previous log.
    [[ "${c##*:}" -le 1 ]] || fail "report edge: $pod restarted ${c##*:} times, so its older logs are gone and cannot prove that no warning was logged"
  done
done <"$WORK/after"
# A restart or a new pod while the logs were read would hide a log (Kimi review of REPORT-6).
if list "$WORK/end" && ! cmp -s "$WORK/after" "$WORK/end"; then
  fail "report edge: the ruum-gateway pods changed while their logs were read; run it again when they are stable"
fi
[[ $failed == 0 && $readerr == 0 ]] &&
  pass "report edge: no report request without a usable X-Forwarded-For in $logs gateway logs"
finish
