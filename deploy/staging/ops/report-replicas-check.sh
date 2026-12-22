#!/usr/bin/env bash
# The report handoff across the gateway replicas on staging (card GW-SHARED, backlog T-235). In
# the tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh env RUUM_REPORT_HOST=<host of a public, approved, live app> \
#     bash deploy/staging/ops/report-replicas-check.sh
#
# (or STG_SMOKE_REPORT_HOST in secrets.env; the app's setting report_widget.enabled must be on, else
# the handoff answers 404: card GATEWAY-3). The check talks to two gateway pods directly
# (kubectl port-forward to each), so it knows which replica answers each step:
#
# 1. At least two Running and Ready pods of ruum-gateway (the chart refuses fewer than 2).
# 2. For both orders (A then B, B then A): the handoff on one pod (GET
#    /.ruum/v1/reports/handoff, Host the app, Sec-Fetch-Mode navigate, Sec-Fetch-Dest document)
#    answers 302 to https://<platform>/report/callback with a code; createReportSession on the
#    other pod (Host the platform, the state cookie, Origin the platform) answers 201 with a
#    report session; the preview on the first pod with that session and its CSRF token answers
#    200; the same code a second time, on the first pod, answers 400 (spent on every replica).
# 3. A handoff from a frame (Sec-Fetch-Dest iframe) answers 400.
#
# Before card GW-SHARED step 2 failed: a code was known only to the pod that made it. The check
# files no report (no issue is made) and prints no code, cookie or token. Without a report host:
# SKIP (exit 0). RUUM_STAGING_PUBLIC: the platform host (default staging.ruum.space).
# status.sh --checks runs it (backlog T-326) with STG_SMOKE_REPORT_HOST of secrets.env;
# tests/report-replicas.sh tests it offline with a fake kubectl and curl. Step 2 needs the
# gateway's credential for the core's report routes (Secret ruum/ruum-gateway-telemetry, card
# REPORT-5): without it the session answers 503 ("no gateway credential for reports").
# No edge is in front of a port-forward, so the check does the edge's part: every request has an
# X-Forwarded-For with the test address 192.0.2.1 (TEST-NET-1, RFC 5737: nobody's address). So the
# handoffs count in the bucket of that address, and the gateway does not log its warning of a
# proxy without a usable X-Forwarded-For; on staging that warning then means real traffic
# (ops/report-edge-check.sh fails on it; card REPORT-6, backlog T-348).
# The state, the code, the report cookie and the CSRF token go to curl on stdin (-K -), never in
# a process's arguments, and live in variables that no child process inherits (`local +x`;
# Kimi review of REPORT-5), and a shell trace (bash -x) is turned off: it would print them.
{ set +x; } 2>/dev/null
set -uo pipefail
PUBLIC="${RUUM_STAGING_PUBLIC:-staging.ruum.space}"
SECRETS="${RUUM_SECRETS_FILE:-$HOME/.config/ruum/secrets.env}"
secret() { grep -E "^$1=" "$SECRETS" 2>/dev/null | tail -n 1 | cut -d= -f2- || true; }
HOST="${RUUM_REPORT_HOST:-$(secret STG_SMOKE_REPORT_HOST)}"
CLIENT=192.0.2.1
failed=0
pass() { printf 'PASS %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*"; failed=1; }

if [[ -z "$HOST" ]]; then
  echo "SKIP report replicas: no RUUM_REPORT_HOST (STG_SMOKE_REPORT_HOST), the host of a public live app"
  exit 0
fi
if [[ ! "$HOST" =~ ^[a-z0-9.-]+$ || ! "$PUBLIC" =~ ^[a-z0-9.-]+$ ]]; then
  echo "FAIL report replicas: a host is not a plain DNS name" >&2
  exit 64
fi

WORK="$(mktemp -d)"
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  for p in "${PIDS[@]}"; do wait "$p" 2>/dev/null || true; done
  rm -rf "$WORK"
}
trap cleanup EXIT

# 1. Two ready gateway pods.
mapfile -t PODS < <(kubectl -n ruum get pods -l app=ruum-gateway --field-selector status.phase=Running \
  -o jsonpath='{range .items[*]}{.metadata.name}{" "}{.status.conditions[?(@.type=="Ready")].status}{"\n"}{end}' \
  --request-timeout=20s 2>"$WORK/err" | awk '$2 == "True" {print $1}')
if (( ${#PODS[@]} < 2 )); then
  fail "fewer than 2 ready ruum-gateway pods (${#PODS[@]}): $(tail -n 1 "$WORK/err")"
  exit 1
fi
pass "${#PODS[@]} ready ruum-gateway pods"

# forward POD: a local port forwarded to the pod's 8494, in PORT (empty when it did not start).
# It runs in this shell (not in $(...)), so cleanup knows the forwarder (Kimi review of
# GW-SHARED, finding 3).
forward() {
  local pod="$1" out="$WORK/pf-$1"
  PORT=""
  kubectl -n ruum port-forward "pod/$pod" :8494 >"$out" 2>&1 </dev/null &
  PIDS+=($!)
  for _ in $(seq 1 75); do
    PORT="$(sed -n 's/^Forwarding from 127\.0\.0\.1:\([0-9]*\) .*/\1/p' "$out" | head -1)"
    [[ -n "$PORT" ]] && break
    sleep 0.2
  done
}
forward "${PODS[0]}"; A="$PORT"
forward "${PODS[1]}"; B="$PORT"
if [[ -z "$A" || -z "$B" ]]; then
  fail "kubectl port-forward to the gateway pods did not start"
  exit 1
fi

# The values that go into curl's config (all of them plain tokens; a config line quotes them).
plain() { [[ "$1" =~ ^[A-Za-z0-9._~+/=-]+$ ]]; }

# handoff PORT STATE [DEST]: the status and Location header of a handoff (headers in $WORK/h).
# printf is a builtin: the URL with the state reaches curl on stdin only.
handoff() {
  printf 'url = "http://127.0.0.1:%s/.ruum/v1/reports/handoff?state=%s"\nheader = "Host: %s"\nheader = "Sec-Fetch-Mode: navigate"\nheader = "Sec-Fetch-Dest: %s"\nheader = "X-Forwarded-For: %s"\n' \
    "$1" "$2" "$HOST" "${3:-document}" "$CLIENT" |
    curl -s -o /dev/null -D "$WORK/h" -w '%{http_code}' --max-time 20 -K -
}

# session PORT STATE CODE BODY HEADERS: createReportSession with the state cookie; the status.
session() {
  printf 'url = "http://127.0.0.1:%s/.ruum-report/v1/session"\nheader = "Host: %s"\nheader = "X-Forwarded-For: %s"\nheader = "Origin: https://%s"\nheader = "Content-Type: application/json"\nheader = "Cookie: __Host-ruum_report_state=%s"\ndata = "{\\"code\\":\\"%s\\",\\"state\\":\\"%s\\"}"\n' \
    "$1" "$PUBLIC" "$CLIENT" "$PUBLIC" "$2" "$3" "$2" |
    curl -s -o "$4" -D "$5" -w '%{http_code}' --max-time 20 -K -
}

# preview PORT COOKIE CSRF: the preview with a report session; the status.
preview() {
  printf 'url = "http://127.0.0.1:%s/.ruum-report/v1/preview"\nheader = "Host: %s"\nheader = "X-Forwarded-For: %s"\nheader = "Origin: https://%s"\nheader = "Ruum-Report-Csrf: %s"\nheader = "Cookie: __Host-ruum_report=%s"\n' \
    "$1" "$PUBLIC" "$CLIENT" "$PUBLIC" "$3" "$2" |
    curl -s -o /dev/null -w '%{http_code}' --max-time 30 -K -
}

# round FIRST SECOND NAME: the handoff on FIRST, the session on SECOND, the preview on FIRST.
round() {
  local +x first="$1" second="$2" name="$3" state code loc status cookie csrf
  state="$(openssl rand -hex 24)"
  status="$(handoff "$first" "$state")"
  loc="$(tr -d '\r' <"$WORK/h" | sed -n 's/^[Ll]ocation: //p' | head -1)"
  if [[ "$status" != 302 || "$loc" != "https://$PUBLIC/report/callback?"* ]]; then
    fail "$name: the handoff answered $status (want 302 to https://$PUBLIC/report/callback; 404: is report_widget.enabled of the app on?)"
    return
  fi
  code="$(sed -n 's/.*[?&]code=\([A-Za-z0-9_-]*\).*/\1/p' <<<"$loc")"
  [[ -n "$code" ]] || { fail "$name: the handoff gave no code"; return; }
  status="$(session "$second" "$state" "$code" "$WORK/s" "$WORK/sh")"
  if [[ "$status" != 201 ]]; then
    fail "$name: the code of one pod answered $status on the other pod (want 201)"
    return
  fi
  cookie="$(tr -d '\r' <"$WORK/sh" | sed -n 's/^[Ss]et-[Cc]ookie: __Host-ruum_report=\([^;]*\);.*/\1/p' | head -1)"
  csrf="$(sed -n 's/.*"csrf_token":"\([A-Za-z0-9_-]*\)".*/\1/p' "$WORK/s")"
  if ! plain "$cookie" || ! plain "$csrf"; then
    fail "$name: the session answer has no plain report cookie or CSRF token"
    return
  fi
  status="$(preview "$first" "$cookie" "$csrf")"
  [[ "$status" == 200 ]] || { fail "$name: the preview on the first pod answered $status (want 200)"; return; }
  status="$(session "$first" "$state" "$code" /dev/null /dev/null)"
  [[ "$status" == 400 ]] || { fail "$name: a spent code answered $status on the first pod (want 400)"; return; }
  pass "$name: handoff, session and preview across the two pods; the code works once"
}

round "$A" "$B" "${PODS[0]} -> ${PODS[1]}"
round "$B" "$A" "${PODS[1]} -> ${PODS[0]}"

# 3. A frame gets no code.
status="$(handoff "$A" "$(openssl rand -hex 24)" iframe)"
[[ "$status" == 400 ]] && pass "a handoff from a frame answers 400" || fail "a handoff from a frame answered $status (want 400)"

[[ $failed == 0 ]] && echo "report replicas: all checks passed"
exit "$failed"
