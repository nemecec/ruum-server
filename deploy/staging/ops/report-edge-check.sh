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
# 1. Two requests through the public edge, one per route of the edge to the gateway. The gateway
#    says in the header Ruum-Report-Address of its answer where it took the client address of
#    that same request from (crates/ruum-gateway/src/reports/address.rs, mark); it must be
#    "forwarded", once:
#    - a filing without a report session (POST https://<platform>/.ruum-report/v1/reports) is
#      refused with 401, after the gateway read its address. It counts in no limit.
#    - a handoff (https://<host>/.ruum/v1/reports/handoff) answers 302 to
#      https://<platform>/report/callback with a code and this request's state, or 429 when an
#      allowance is used up: anybody can use up a public app's 600 anonymous handoffs an hour,
#      and that must not stop a release (Kimi review of REPORT-6). A 503 is asked again twice.
# 2. The log of every ruum-gateway pod (the current container, and the previous one of a
#    container that restarted) is read after the requests, and the warning is not in it: no real
#    report request since the pods started came without a usable header either. A log that lost
#    its first lines (Kubernetes rotated it: an app can make the gateway log a lot), or an older
#    log that is gone after a second restart, is a NOTE and no failure: part 1 needs no log. The
#    pods and their restarts must be the same before the requests and after the last read.
#
# ops/report-replicas-check.sh talks to the pods without the edge and sends the header itself.
# What it does not prove: that the address is the client's own and not another one that the edge
# made up (the gateway tells no address).
#
# It reads pods and logs with the observer's kubeconfig only (backlog O-51), files no report and
# prints no state, no code and no log line. The code is never redeemed and ends after 60 s. A
# cluster read that keeps failing is an ERROR line (ops/kube-read.sh, card OPS-8), exit 2; a
# FAIL is exit 1; no report host: SKIP, exit 0. status.sh --checks runs it, and release.sh stops
# on a FAIL, on an ERROR and without the success line (so also on a SKIP), and repeats a NOTE as
# a warning. tests/report-edge.sh tests it offline. No shell trace (bash -x): it would print the
# state and the code.
#
# Settings: RUUM_STAGING_PUBLIC (the platform host, default staging.ruum.space);
# RUUM_REPORT_LOG_WAIT (seconds between the requests and the reads, and between two tries of a
# handoff, default 3).
{ set +x; } 2>/dev/null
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
note() { printf 'NOTE %s\n' "$*"; }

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

# 1. The two requests through the edge. The same CA rule as ops/smoke.sh.
# ask HOST CONFIG: one request with this curl config (on stdin, never in the arguments): its
# status in $status, its headers in $WORK/h, the value of Ruum-Report-Address in $source (all
# values, so two headers are no "forwarded").
ask() {
  local issuer K=()
  issuer="$(echo | openssl s_client -connect "$1:443" -servername "$1" 2>/dev/null | openssl x509 -noout -issuer 2>/dev/null || true)"
  case "$issuer" in *STAGING* | *"Fake LE"*) K=(-k) ;; esac
  : >"$WORK/h"
  status="$(printf '%s' "$2" | curl -s ${K[@]+"${K[@]}"} -o /dev/null -D "$WORK/h" -w '%{http_code}' --max-time 30 -K -)" || status=000
  [[ "$status" =~ ^[0-9]{3}$ ]] || status=000
  source="$(tr -d '\r' <"$WORK/h" | sed -n 's/^[Rr][Uu][Uu][Mm]-[Rr][Ee][Pp][Oo][Rr][Tt]-[Aa][Dd][Dd][Rr][Ee][Ss][Ss]: *//p')"
}
# from_edge WHAT: whether the gateway took the address of this request from the edge.
from_edge() {
  case "$source" in
    forwarded) return 0 ;;
    proxy) fail "report edge: $1 reached the gateway without a usable X-Forwarded-For: anonymous reporters share one address bucket" ;;
    peer) fail "report edge: $1 reached the gateway from a public address, not through the edge" ;;
    *) fail "report edge: $1 answered $status without one Ruum-Report-Address of the gateway, so its client address is not proven" ;;
  esac
  return 1
}
declare +x status source state loc config

config="$(printf 'url = "https://%s/.ruum-report/v1/reports"\nrequest = "POST"\ndata = ""\n' "$PUBLIC")"
ask "$PUBLIC" "$config"
if from_edge "a filing through the edge"; then
  if [[ "$status" == 401 ]]; then
    pass "report edge: the gateway takes the client address of a filing from the edge (401 without a report session)"
  else
    fail "report edge: a filing without a report session answered $status (want 401)"
  fi
fi

for try in 1 2 3; do
  state="$(openssl rand -hex 24)"
  config="$(printf 'url = "https://%s/.ruum/v1/reports/handoff?state=%s"\nheader = "Sec-Fetch-Mode: navigate"\nheader = "Sec-Fetch-Dest: document"\n' "$HOST" "$state")"
  ask "$HOST" "$config"
  # A 503 of the gateway is a busy moment of the app's tenant or of the report store.
  [[ "$status" == 503 && $try != 3 ]] || break
  sleep "$LOG_WAIT"
done
if from_edge "a handoff through the edge"; then
  # Exactly one Location, with a code and the state of this request.
  loc="$(tr -d '\r' <"$WORK/h" | sed -n 's/^[Ll][Oo][Cc][Aa][Tt][Ii][Oo][Nn]: *//p')"
  if [[ "$status" == 302 && "$loc" =~ ^https://([a-z0-9.-]+)/report/callback\?code=[A-Za-z0-9_-]+\&state=([0-9a-f]+)$ &&
    "${BASH_REMATCH[1]}" == "$PUBLIC" && "${BASH_REMATCH[2]}" == "$state" ]]; then
    pass "report edge: the gateway takes the client address of a handoff from the edge (302 with a code)"
  elif [[ "$status" == 429 ]]; then
    pass "report edge: the gateway takes the client address of a handoff from the edge (429: an allowance of handoffs is used up)"
  else
    fail "report edge: a handoff through the edge answered $status (want 302 to https://$PUBLIC/report/callback with a code and the request's state, or 429)"
  fi
fi

# 2. The warning in the gateway's logs.
sleep "$LOG_WAIT"
list "$WORK/after" || finish
if ! cmp -s "$WORK/before" "$WORK/after"; then
  fail "report edge: the ruum-gateway pods changed during the check (a rollout or a restart); run it again when they are stable"
fi

# scan WHAT LOGS-ARGS...: one container log. It must not have the warning; without the gateway's
# start line it is not complete (a NOTE).
logs=0
scan() {
  local what="$1" n size whole=1
  shift
  if ! kread --nonempty k logs "$@" --limit-bytes="$LIMIT" >"$WORK/log"; then
    unread "report edge: could not read the log of $what: $(kread_err)"
    return
  fi
  size="$(wc -c <"$WORK/log" | tr -d ' ')"
  if [[ "$size" -ge "$LIMIT" ]]; then
    note "report edge: the log of $what is over $LIMIT bytes; only that much was searched for the warning"
    whole=0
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
    note "report edge: the log of $what does not have the gateway's start line (rotated), so an earlier warning may be lost"
  else
    logs=$((logs + whole))
  fi
}
while read -r pod _ containers; do
  for c in $containers; do
    scan "$pod" "$pod" -c "${c%%:*}"
    [[ "${c##*:}" == 0 ]] || scan "$pod before its restart" "$pod" -c "${c%%:*}" --previous
    # Kubernetes keeps only one previous log.
    [[ "${c##*:}" -le 1 ]] || note "report edge: $pod restarted ${c##*:} times, so its older logs are gone and an earlier warning may be lost"
  done
done <"$WORK/after"
# A restart or a new pod while the logs were read would hide a log (Kimi review of REPORT-6).
if list "$WORK/end" && ! cmp -s "$WORK/after" "$WORK/end"; then
  fail "report edge: the ruum-gateway pods changed while their logs were read; run it again when they are stable"
fi
[[ $failed == 0 && $readerr == 0 ]] &&
  pass "report edge: no warning of a report request without a usable X-Forwarded-For ($logs complete gateway logs)"
finish
