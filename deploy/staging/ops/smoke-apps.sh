#!/usr/bin/env bash
# Smoke checks of the app runtime on staging (card I-6, milestone M2), without any sign-in. Runs on
# the Mac (curl, openssl, dig or host); reads only public endpoints. status.sh --checks runs it.
#
#   ops/smoke-apps.sh       exit 1 when a check fails; 2 when a test app got no place in its space
#                           (BLOCKED, and no success line; card OPS-12); another BLOCKED line is no failure
#
# 1. DNS: any name under the apps domain resolves to the load balancer (the addresses of the
#    platform host).
# 2. On-demand TLS: a host of an app that does not exist gets no certificate (ruum-server's ask
#    endpoint answers 404 for it).
# 3. A static app (RUUM_STAGING_SMOKE_STATIC, or STG_SMOKE_STATIC_HOST in secrets.env: the host of
#    a live static app, for example site.<tenant slug>.apps.staging.ruumapps.net, deployed once by
#    the person over MCP or the UI): it has a certificate and no Server header; a request without
#    a session goes to the gateway's sign-in (/.ruum/v1/auth/start) and from there to the
#    platform's /v1/auth/login; a public app answers 200 at once. Not set: SKIP.
#    HSTS: the gateway (crates/ruum-gateway proxy.rs security_headers, card G-1a) sends
#    `max-age=31536000` on every answer of an app host, for that host only. The check wants HSTS
#    with a max-age and without includeSubDomains or preload: those would pin every tenant's and
#    app's name under ruumapps.net, and preload cannot be taken back. (The rule "no HSTS on
#    ruumapps.net" of stgsec S-6 dates from the untrusted Let's Encrypt staging CA; it still holds
#    for the edge and the content host, ops/smoke.sh.) The gateway does not know the edge's ACME
#    issuer, so with the staging CA it still sends a year; a browser ignores HSTS over a
#    certificate it does not trust (RFC 6797 section 8.1), and the check prints a NOTE.
# 4. A node22 app (RUUM_STAGING_SMOKE_NODE22, or STG_SMOKE_NODE22_HOST): the same checks. Only with
#    RUUM_STAGING_SMOKE_NODE22_READY=1, which status.sh --checks sets (card APPS-STG: the
#    Kubernetes runtime driver, the builder and the cluster registry are on since 2026-11-29,
#    decision 0008-5, README "node22 apps on staging"). Set and empty, the check prints BLOCKED
#    (a cluster with node22 apps off). A public test
#    app (STG_SMOKE_NODE22_PUBLIC=1) must answer 200, and with STG_SMOKE_NODE22_BODY its page must
#    hold that text: that proves the instance runs in its sandbox behind the gateway (a gateway
#    502 or a sign-in redirect fails). A private app gets the sign-in checks only.
# Content behind the sign-in (the page itself) is the person's browser check (README "The app
# runtime"): agents cannot sign in.
set -uo pipefail
PUBLIC="${RUUM_STAGING_PUBLIC:-staging.ruum.space}"
APPS="${RUUM_STAGING_APPS:-apps.staging.ruumapps.net}"
SECRETS="${RUUM_SECRETS_FILE:-$HOME/.config/ruum/secrets.env}"
failed=0
pass() { app_say "PASS $*"; }
fail() { app_say "FAIL $*"; failed=1; }
# shellcheck source=app-call.sh
. "$(dirname "${BASH_SOURCE[0]}")/app-call.sh"
busy=0
secret() { grep -E "^$1=" "$SECRETS" 2>/dev/null | tail -n 1 | cut -d= -f2- || true; }

# The A and AAAA records of a name, sorted, one line.
addrs() {
  local n="$1"
  if command -v dig >/dev/null; then
    { dig +short A "$n"; dig +short AAAA "$n"; } | grep -E '^[0-9a-fA-F.:]+$' | sort | tr '\n' ' '
  else
    host "$n" 2>/dev/null | awk '/has (IPv6 )?address/ {print $NF}' | sort | tr '\n' ' '
  fi
}

# 1. DNS.
want="$(addrs "$PUBLIC")"
rnd="x$(openssl rand -hex 4).y$(openssl rand -hex 4).$APPS"
got="$(addrs "$rnd")"
if [[ -n "$want" && "$got" == "$want" ]]; then
  pass "DNS: $rnd resolves to the load balancer ($got)"
else
  fail "DNS: $rnd resolves to '${got:-nothing}', not the load balancer '$want' (tofu/cluster dns.tf *.apps.staging)"
fi

# The CA: the Let's Encrypt staging CA is not trusted by curl; then -k, and the issuer is checked.
issuer="$(echo | openssl s_client -connect "$PUBLIC:443" -servername "$PUBLIC" 2>/dev/null | openssl x509 -noout -issuer 2>/dev/null || true)"
K=()
case "$issuer" in *STAGING* | *"Fake LE"*) K=(-k) ;; esac
# shellcheck disable=SC2034 # app_call and app_whole read it
APP_CURL=(${K[@]+"${K[@]}"})
# c ARGUMENTS...: one request; an output only of a whole answer (ops/app-call.sh).
c() { app_whole --max-time 30 "$@"; }

# 2. No certificate for an app host that no app has (ask endpoint, fails closed).
if echo | openssl s_client -connect "$PUBLIC:443" -servername "$rnd" 2>/dev/null | grep -q 'BEGIN CERTIFICATE'; then
  fail "a certificate for the unknown app host $rnd"
else
  pass "no certificate for an unknown app host"
fi

# hsts_fields HEAD: the value of every Strict-Transport-Security field of the response header
# block HEAD (CR removed), one per line, empty values kept as empty lines; optional whitespace
# after the colon.
hsts_fields() {
  awk 'tolower($0) ~ /^strict-transport-security[ \t]*:/ { sub(/^[^:]*:[ \t]*/, ""); sub(/[ \t]+$/, ""); print }' <<<"$1"
}

# hsts_app HEAD: nothing when the response header block HEAD carries the HSTS an app host must
# send, else the problem. Exactly one Strict-Transport-Security field, empty and malformed ones
# counted, the colon right after the name, no continuation line (obs-fold), not empty (a
# browser obeys only the first, RFC 6797 section 8.1), exactly one max-age, above 0
# (max-age=0 removes HSTS), neither includeSubDomains nor preload. tests/run.sh runs it.
hsts_app() {
  local n v age
  n="$(grep -ciE '^strict-transport-security[[:space:]]*:' <<<"$1" || true)"
  if [[ "$n" == 0 ]]; then
    echo "no HSTS (the gateway sets it per app host)"
    return
  elif [[ "$n" != 1 ]]; then
    echo "$n HSTS fields (exactly one is wanted)"
    return
  fi
  if ! grep -qiE '^strict-transport-security:' <<<"$1"; then
    echo "a malformed HSTS field (whitespace before the colon)"
    return
  elif [[ -n "$(awk 'f && /^[ \t]/ { print; exit } { f = (tolower($0) ~ /^strict-transport-security[ \t]*:/) }' <<<"$1")" ]]; then
    echo "a folded HSTS field (a continuation line)"
    return
  fi
  v="$(hsts_fields "$1")"
  if [[ -z "$v" ]]; then
    echo "an empty HSTS field"
    return
  fi
  n="$(grep -oiE '(^|;)[[:space:]]*max-age[[:space:]]*=' <<<"$v" | wc -l | tr -d ' ')"
  age="$(sed -nE 's/^(.*;)?[[:space:]]*[mM][aA][xX]-[aA][gG][eE]=([0-9]+)[[:space:]]*(;.*)?$/\2/p' <<<"$v")"
  if [[ "$n" != 1 || -z "$age" ]]; then
    echo "HSTS without exactly one numeric max-age: '$v'"
  elif [[ ! "$age" =~ [1-9] ]]; then
    echo "HSTS with max-age=0 (that removes HSTS): '$v'"
  elif grep -qiE 'includesubdomains|preload' <<<"$v"; then
    echo "HSTS with includeSubDomains or preload: '$v'"
  fi
}

# app_awake KIND HOST: waits until the app answers (200) or the gateway starts its sign-in (302). An app
# without a place in its space (card OPS-12, ops/app-call.sh) is BLOCKED with the reason, and the last line
# is no success line. Any other answer stays for the checks below, which fail it.
app_ready() { case "$APP_CODE" in 200 | 302) echo ok ;; *) app_state "$APP_CODE" "$APP_BODY" ;; esac; }
app_awake() {
  local rc=0
  app_ask 40 "https://$2/" app_ready || rc=$?
  [[ $rc == 3 ]] || return 0
  printf 'BLOCKED %s: %s did not start: %s, also after %s s (no place for a test app, not a check result)\n' "$1" "$2" "$APP_BUSY_WHY" "$APP_BUSY_WAIT"
  busy=1
  return 1
}

# app_checks KIND HOST: the checks of a live app host without a session.
app_checks() {
  local kind="$1" host="$2" cert head code loc hsts problem
  cert="$(echo | openssl s_client -connect "$PUBLIC:443" -servername "$host" 2>/dev/null | openssl x509 -noout -text 2>/dev/null || true)"
  if [[ "$cert" == *"DNS:$host"* ]]; then pass "$kind: $host has its own certificate"; else fail "$kind: no certificate for $host (is the app live? ask endpoint)"; return; fi
  if ! head="$(c -o /dev/null -D - "https://$host/" | tr -d '\r')"; then fail "$kind: $host gives no whole answer"; return; fi
  code="$(awk 'NR == 1 {print $2}' <<<"$head")"
  loc="$(awk -F': ' 'tolower($1) == "location" {print $2}' <<<"$head")"
  hsts="$(hsts_fields "$head")"
  problem="$(hsts_app "$head")"
  if [[ -n "$problem" ]]; then
    fail "$kind: $host: $problem"
  else
    pass "$kind: HSTS for $host only ($hsts)"
    case "$issuer" in *STAGING* | *"Fake LE"*) echo "NOTE $kind: the edge uses the Let's Encrypt staging CA, but the gateway does not know the issuer and sends '$hsts'; browsers ignore HSTS over an untrusted certificate (backlog KEK-3)" ;; esac
  fi
  grep -qi '^server:' <<<"$head" && fail "$kind: a Server header on $host" || pass "$kind: no Server header"
  case "$code" in
    200) pass "$kind: $host answers 200 (a public app)" ;;
    302)
      if [[ "$loc" == /.ruum/v1/auth/start* ]]; then
        pass "$kind: without a session the gateway starts its sign-in ($loc)"
        loc="$(c -o /dev/null -w '%{redirect_url}' "https://$host$loc")" || loc="nowhere (no whole answer)"
        [[ "$loc" == "https://$PUBLIC/v1/auth/login"* ]] && pass "$kind: the sign-in goes to the platform (https://$PUBLIC/v1/auth/login)" ||
          fail "$kind: the gateway's sign-in goes to '${loc%%\?*}', not https://$PUBLIC/v1/auth/login"
      else
        fail "$kind: $host redirects to '$loc', not the gateway's sign-in"
      fi
      ;;
    *) fail "$kind: $host answers ${code:-nothing} (want 200 for a public app, 302 to the sign-in otherwise)" ;;
  esac
}

# 3. A static app.
static="${RUUM_STAGING_SMOKE_STATIC:-$(secret STG_SMOKE_STATIC_HOST)}"
if [[ -n "$static" ]]; then
  [[ "$static" == *".$APPS" ]] || { fail "the static smoke host $static is not under $APPS"; static=""; }
  [[ -z "$static" ]] || app_checks static "$static"
else
  echo "SKIP static app: no STG_SMOKE_STATIC_HOST (the person deploys one static app once; README \"The app runtime\")"
fi

# 4. A node22 app.
node="${RUUM_STAGING_SMOKE_NODE22:-$(secret STG_SMOKE_NODE22_HOST)}"
public="${RUUM_STAGING_SMOKE_NODE22_PUBLIC:-$(secret STG_SMOKE_NODE22_PUBLIC)}"
body="${RUUM_STAGING_SMOKE_NODE22_BODY:-$(secret STG_SMOKE_NODE22_BODY)}"
if [[ "${RUUM_STAGING_SMOKE_NODE22_READY:-}" != 1 ]]; then
  echo "BLOCKED node22 app: RUUM_STAGING_SMOKE_NODE22_READY is not 1 (status.sh --checks sets it; empty only where node22 apps are off, README \"node22 apps on staging\")"
elif [[ -n "$node" && "$node" == *".$APPS" ]]; then
  # (not a pass: without a place the checks of the app do not run)
  awake=1
  app_awake node22 "$node" || awake=0
  [[ $awake == 0 ]] || app_checks node22 "$node"
  if [[ $awake == 1 && "$public" == 1 ]]; then
    page="$(c -w '\n%{http_code}' "https://$node/")" || page=""
    code="${page##*$'\n'}"
    if [[ "$code" != 200 ]]; then
      fail "node22: the public app $node answers ${code:-nothing whole}, not 200 (502: the gateway has no running instance; see the deployment's stages and the server log; 'a sandbox start failed code=\"image_not_found\"' there: the app's image is not in the cluster registry, deploy and publish the app again, README \"node22 apps on staging\" step 6)"
    elif [[ -n "$body" && "$page" != *"$body"* ]]; then
      fail "node22: the page of $node does not hold STG_SMOKE_NODE22_BODY"
    else
      pass "node22: the public app $node answers 200 from its sandbox${body:+ with the expected text}"
    fi
  fi
else
  fail "node22 app: RUUM_STAGING_SMOKE_NODE22_READY=1 needs STG_SMOKE_NODE22_HOST under $APPS"
fi

if [[ $failed != 0 ]]; then echo "smoke-apps: FAILED"; exit 1
elif [[ $busy != 0 ]]; then echo "smoke-apps: INCOMPLETE (a test app got no place in its space: run it again when other apps of the space sleep)"; exit 2
fi
echo "smoke-apps: all checks passed"
