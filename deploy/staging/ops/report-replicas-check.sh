#!/usr/bin/env bash
# The report handoff across the gateway replicas on staging (card GW-SHARED, backlog T-235). In
# the tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh env RUUM_REPORT_HOST=<host of a public, approved, live app> \
#     bash deploy/staging/ops/report-replicas-check.sh
#
# (or STG_SMOKE_REPORT_HOST in secrets.env). The check talks to two gateway pods directly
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
set -uo pipefail
PUBLIC="${RUUM_STAGING_PUBLIC:-staging.ruum.space}"
SECRETS="${RUUM_SECRETS_FILE:-$HOME/.config/ruum/secrets.env}"
secret() { grep -E "^$1=" "$SECRETS" 2>/dev/null | tail -n 1 | cut -d= -f2- || true; }
HOST="${RUUM_REPORT_HOST:-$(secret STG_SMOKE_REPORT_HOST)}"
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

# handoff PORT STATE [DEST]: the status and Location header of a handoff (headers in $WORK/h).
handoff() {
  curl -s -o /dev/null -D "$WORK/h" -w '%{http_code}' --max-time 20 \
    -H "Host: $HOST" -H 'Sec-Fetch-Mode: navigate' -H "Sec-Fetch-Dest: ${3:-document}" \
    "http://127.0.0.1:$1/.ruum/v1/reports/handoff?state=$2"
}

# round FIRST SECOND NAME: the handoff on FIRST, the session on SECOND, the preview on FIRST.
round() {
  local first="$1" second="$2" name="$3" state code loc status cookie csrf
  state="$(openssl rand -hex 24)"
  status="$(handoff "$first" "$state")"
  loc="$(tr -d '\r' <"$WORK/h" | sed -n 's/^[Ll]ocation: //p' | head -1)"
  if [[ "$status" != 302 || "$loc" != "https://$PUBLIC/report/callback?"* ]]; then
    fail "$name: the handoff answered $status (want 302 to https://$PUBLIC/report/callback)"
    return
  fi
  code="$(sed -n 's/.*[?&]code=\([A-Za-z0-9_-]*\).*/\1/p' <<<"$loc")"
  [[ -n "$code" ]] || { fail "$name: the handoff gave no code"; return; }
  status="$(curl -s -o "$WORK/s" -D "$WORK/sh" -w '%{http_code}' --max-time 20 \
    -H "Host: $PUBLIC" -H "Origin: https://$PUBLIC" -H 'Content-Type: application/json' \
    -H "Cookie: __Host-ruum_report_state=$state" \
    --data "{\"code\":\"$code\",\"state\":\"$state\"}" \
    "http://127.0.0.1:$second/.ruum-report/v1/session")"
  if [[ "$status" != 201 ]]; then
    fail "$name: the code of one pod answered $status on the other pod (want 201)"
    return
  fi
  cookie="$(tr -d '\r' <"$WORK/sh" | sed -n 's/^[Ss]et-[Cc]ookie: __Host-ruum_report=\([^;]*\);.*/\1/p' | head -1)"
  csrf="$(sed -n 's/.*"csrf_token":"\([A-Za-z0-9_-]*\)".*/\1/p' "$WORK/s")"
  if [[ -z "$cookie" || -z "$csrf" ]]; then
    fail "$name: the session answer has no report cookie or CSRF token"
    return
  fi
  status="$(curl -s -o /dev/null -w '%{http_code}' --max-time 30 \
    -H "Host: $PUBLIC" -H "Origin: https://$PUBLIC" -H "Ruum-Report-Csrf: $csrf" \
    -H "Cookie: __Host-ruum_report=$cookie" "http://127.0.0.1:$first/.ruum-report/v1/preview")"
  [[ "$status" == 200 ]] || { fail "$name: the preview on the first pod answered $status (want 200)"; return; }
  status="$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 \
    -H "Host: $PUBLIC" -H "Origin: https://$PUBLIC" -H 'Content-Type: application/json' \
    -H "Cookie: __Host-ruum_report_state=$state" \
    --data "{\"code\":\"$code\",\"state\":\"$state\"}" \
    "http://127.0.0.1:$first/.ruum-report/v1/session")"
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
