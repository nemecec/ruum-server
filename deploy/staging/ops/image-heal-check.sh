#!/usr/bin/env bash
# The staging check of card APP-HEAL (backlog T-288): a lost app image comes back by itself, with
# no person. In the tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/image-heal-check.sh --tenant <uuid> --app <uuid> --host <app host> [--body <text>]
#
#   --tenant, --app  the IDs of a public node22 test app with a live deployment (node22-smoke:
#                    its repository in the cluster registry is ruum/<tenant>/<app>)
#   --host           its live host, for example node22-smoke.<tenant slug>.apps.staging.ruumapps.net
#                    (the server compares it with the app: a host of another app deletes nothing)
#   --body           a text its page must hold (node22-smoke: ruum-node22-smoke)
#
# 1. Before: https://<host>/ answers 200 (and holds the text).
# 2. `ruum-server image-heal <tenant> <app> --drop-for-check <host>` in one ruum-server pod
#    deletes the live image from the registry and stops the live deployment's instances (what a
#    lost registry volume does). It prints the deleted digest and its deployment. It deletes
#    nothing when the host is not the app's or the stored source could not rebuild the image.
#    When it fails, the image may be gone already: the script then asks for the rebuild itself
#    (`ruum-server image-heal <tenant> <app>`), says how that ended, and fails.
# 3. Then https://<host>/ is asked every RUUM_HEAL_POLL seconds (default 10) until it answers 200
#    and holds the text, at most RUUM_HEAL_WAIT seconds (default 900): the first request starts
#    the app, the start finds the image gone, and the platform rebuilds it from the release's
#    stored source. Meanwhile the gateway shows its starting page (503), never a 502.
# 4. The ruum-server logs (every pod) hold the audit line `app.image_heal_ended` with
#    `state="done"` for the app, the deployment and the digest that step 2 deleted.
#
# Changes: deletes the live image of the named app and stops its instances; the platform then
# rebuilds the image. Nothing else. No secret is read or printed. Exit 0 when every line is
# PASS, 1 on any FAIL, 2 on bad arguments.
set -uo pipefail
SERVER_NS=ruum
WAIT="${RUUM_HEAL_WAIT:-900}"
POLL="${RUUM_HEAL_POLL:-10}"

usage() { sed -n '2,12p' "$0" >&2; exit 2; }
UUID_RE='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
tenant="" app="" host="" body=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --tenant) tenant="${2:-}"; shift 2 || usage ;;
    --app) app="${2:-}"; shift 2 || usage ;;
    --host) host="${2:-}"; shift 2 || usage ;;
    --body) body="${2:-}"; shift 2 || usage ;;
    *) usage ;;
  esac
done
[[ "$tenant" =~ $UUID_RE && "$app" =~ $UUID_RE ]] || usage
[[ "$host" =~ ^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$ ]] || usage
for v in WAIT POLL; do
  [[ "${!v}" =~ ^[0-9]{1,6}$ ]] || { echo "image-heal-check: RUUM_HEAL_$v must be a number" >&2; exit 2; }
done

fail=0
pass() { printf 'PASS %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; fail=1; }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# serves: true when the host answers 200 and (with --body) the page holds the text.
serves() {
  local code
  code="$(curl -s -o "$TMP/page" -w '%{http_code}' --max-time 20 "https://$host/" 2>/dev/null)" || code=000
  echo "$code" >"$TMP/code"
  [[ "$code" == 200 ]] || return 1
  [[ -z "$body" ]] || grep -qF -- "$body" "$TMP/page"
}

# 1. Before.
if serves; then
  pass "before: https://$host/ answers 200${body:+ with its text}"
else
  bad "before: https://$host/ answers $(cat "$TMP/code"), not 200 with its text: the check needs a serving app"
  echo "image-heal check: FAILED"; exit 1
fi

# 2. The drop.
pod="$(kubectl -n "$SERVER_NS" get pods -l app=ruum-server --field-selector=status.phase=Running \
  -o jsonpath='{.items[0].metadata.name}' 2>/dev/null)"
if [[ ! "$pod" =~ ^ruum-server-[a-z0-9-]+$ ]]; then
  bad "no running ruum-server pod in $SERVER_NS"
  echo "image-heal check: FAILED"; exit 1
fi
since="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
if kubectl -n "$SERVER_NS" exec "$pod" -c server -- \
  /app/ruum-server image-heal "$tenant" "$app" --drop-for-check "$host" >"$TMP/drop" 2>&1 &&
  dropped="$(sed -nE 's/^deleted the live image (sha256:[0-9a-f]{64}) of deployment ([0-9a-f-]{36}) .*/\1 \2/p' "$TMP/drop" | head -n 1)" &&
  [[ -n "$dropped" ]]; then
  digest="${dropped% *}" deployment="${dropped#* }"
  pass "drop: $digest of deployment $deployment deleted, the instances stopped"
else
  bad "drop: ruum-server image-heal --drop-for-check failed: $(tail -n 3 "$TMP/drop" | tr '\n' ' ')"
  # The image may be gone although the command failed: never leave the app without it.
  if kubectl -n "$SERVER_NS" exec "$pod" -c server -- \
    /app/ruum-server image-heal "$tenant" "$app" >"$TMP/heal" 2>&1; then
    echo "recovery: $(tail -n 1 "$TMP/heal")"
  else
    bad "recovery: ruum-server image-heal $tenant $app failed, the app may be down: $(tail -n 3 "$TMP/heal" | tr '\n' ' ')"
  fi
  echo "image-heal check: FAILED"; exit 1
fi

# 3. The next requests bring it back.
start=$SECONDS seen502=0
until serves; do
  [[ "$(cat "$TMP/code")" == 502 ]] && seen502=1
  if (( SECONDS - start >= WAIT )); then break; fi
  sleep "$POLL"
done
if serves; then
  pass "after: https://$host/ answers 200${body:+ with its text} again after $((SECONDS - start)) s"
else
  bad "after: https://$host/ still answers $(cat "$TMP/code") after $WAIT s (look for app.image_heal_ended in the ruum-server log)"
fi
if [[ $seen502 == 0 ]]; then
  pass "meanwhile: no 502 (the gateway showed its starting page)"
else
  bad "meanwhile: a 502 answer (a lost image must answer starting, not not_running)"
fi

# 4. The audit line.
found=0
for p in $(kubectl -n "$SERVER_NS" get pods -l app=ruum-server -o jsonpath='{.items[*].metadata.name}' 2>/dev/null); do
  [[ "$p" =~ ^ruum-server-[a-z0-9-]+$ ]] || continue
  # The text format colours field names: the codes go before the match.
  if kubectl -n "$SERVER_NS" logs "$p" -c server --since-time="$since" 2>/dev/null |
    LC_ALL=C sed $'s/\033\\[[0-9;]*m//g' |
    grep -F 'app.image_heal_ended' | grep -F "$app" | grep -F "$deployment" |
    grep -E "old_digest=\"?$digest" | grep -qE 'state="?done'; then
    found=1
  fi
done
if [[ $found == 1 ]]; then
  pass "audit: app.image_heal_ended state done for app $app, deployment $deployment"
else
  bad "audit: no app.image_heal_ended line with state done for app $app, deployment $deployment and $digest since $since"
fi

if [[ $fail == 1 ]]; then echo "image-heal check: FAILED"; exit 1; fi
echo "image-heal check: passed"
