#!/usr/bin/env bash
# Live check of the report headers on the staging edge (backlog T-242, card REPORT-4). Runs on
# the Mac (curl, openssl); reads only public paths, signs in nowhere, sends no report.
#
#   ops/report-headers-check.sh     all checks; exit 1 when one fails
#
# - `/report`, `/report/callback` and `/r` (the report and receipt pages of the web UI):
#   `Referrer-Policy: no-referrer` and `Content-Security-Policy: frame-ancestors 'none'`, each
#   header once (backlog P-201, T-238).
# - `/.ruum-report/v1/preview` without a report session: the app gateway answers (a JSON error,
#   not the web UI's index.html), with `Referrer-Policy: no-referrer`, `Content-Security-Policy:
#   frame-ancestors 'none'` and `Cache-Control: no-store`. The edge sets the site-wide header only when the upstream set none
#   (`?Referrer-Policy`), so this also proves that the gateway's stricter value wins.
# - `/healthz` (the API) and `/` (the web UI): the site-wide `Referrer-Policy:
#   strict-origin-when-cross-origin` is still there.
#
# Settings: RUUM_STAGING_PUBLIC (default staging.ruum.space). status.sh --checks runs it.
set -uo pipefail
PUBLIC="${RUUM_STAGING_PUBLIC:-staging.ruum.space}"
failed=0
pass() { printf 'PASS %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*"; failed=1; }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# The same rule as ops/smoke.sh: while the CA is the Let's Encrypt staging CA, curl uses -k and
# the issuer must be that CA, so a wrong certificate still fails.
issuer="$(echo | openssl s_client -connect "$PUBLIC:443" -servername "$PUBLIC" 2>/dev/null | openssl x509 -noout -issuer 2>/dev/null || true)"
K=()
case "$issuer" in
  *STAGING* | *"Fake LE"*) K=(-k) ;;
  "")
    fail "report headers: no certificate on $PUBLIC"
    echo "report headers: FAILED"
    exit 1
    ;;
esac

# fetch <path>: GET https://$PUBLIC<path>; the status in $code, the headers in $TMP/h, the body
# in $TMP/b. A failed request leaves code 000.
fetch() {
  : >"$TMP/h"
  : >"$TMP/b"
  code="$(curl -sS --max-time 20 ${K[@]+"${K[@]}"} -o "$TMP/b" -D "$TMP/h" -w '%{http_code}' \
    "https://$PUBLIC$1" 2>/dev/null)" || code=000
  [[ "$code" =~ ^[0-9]{3}$ ]] || code=000
}
# values <name>: every value of the header <name> in $TMP/h, one per line (the last answer of
# the request only; curl -D writes no earlier answer here because nothing is followed).
values() {
  tr -d '\r' <"$TMP/h" | awk -v n="$(printf '%s' "$1" | tr 'A-Z' 'a-z')" '
    index($0, ":") { k = tolower(substr($0, 1, index($0, ":") - 1)); v = substr($0, index($0, ":") + 1); sub(/^[ \t]+/, "", v); sub(/[ \t]+$/, "", v); if (k == n) print v }'
}
# one <name> <want> <what>: the header is there exactly once, with this value.
one() {
  local got
  got="$(values "$1")"
  if [[ "$got" == "$2" ]]; then
    pass "$3: $1: $2"
  elif [[ -z "$got" ]]; then
    fail "$3: no $1 header"
  else
    fail "$3: $1 is '$(printf '%s' "$got" | tr '\n' '|' | tr -cd '[:print:]' | head -c 200)' (want '$2' once)"
  fi
}

for p in /report /report/callback /r; do
  fetch "$p"
  if [[ "$code" != 200 ]]; then
    fail "$p answers $code (want 200, the web UI)"
    continue
  fi
  one Referrer-Policy no-referrer "$p"
  one Content-Security-Policy "frame-ancestors 'none'" "$p"
done

fetch /.ruum-report/v1/preview
# Printable characters only: the value comes from the network (Kimi review of REPORT-4).
ctype="$(values Content-Type | head -n 1 | tr -cd '[:print:]' | head -c 200)"
if [[ "$code" =~ ^(401|404|503)$ && "$ctype" == application/json* ]] && grep -q '"error"' "$TMP/b"; then
  pass "/.ruum-report/v1/preview: the app gateway answers ($code, a JSON error)"
else
  fail "/.ruum-report/v1/preview answers $code ($ctype), not a JSON error of the app gateway: is the route on the public site?"
fi
one Referrer-Policy no-referrer /.ruum-report/v1/preview
one Content-Security-Policy "frame-ancestors 'none'" /.ruum-report/v1/preview
one Cache-Control no-store /.ruum-report/v1/preview

for p in /healthz /; do
  fetch "$p"
  if [[ "$code" != 200 ]]; then
    fail "$p answers $code (want 200)"
    continue
  fi
  one Referrer-Policy strict-origin-when-cross-origin "$p (the site-wide header)"
done

[[ $failed == 0 ]] && echo "report headers: all checks passed" || echo "report headers: FAILED"
exit "$failed"
