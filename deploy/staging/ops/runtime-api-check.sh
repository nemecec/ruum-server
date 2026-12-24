#!/usr/bin/env bash
# The runtime API on the real cluster (card RT-DEPLOY, backlog T-253, T-272). In the tools
# container with the admin kubeconfig (status.sh --checks runs it through tool.sh; release.sh
# needs its success line):
#
#   deploy/staging/tool.sh env RUUM_RTAPI_HOST=<host of a public node22 app> \
#     [RUUM_RTAPI_CALLER_HOST=<host of testapps/node22-caller>] bash deploy/staging/ops/runtime-api-check.sh
#
# Without the runtime API's Service: FAIL when the app runtime runs (ruum-gateway), SKIP and pass
# only on a cluster without the app runtime. With it:
# 1. One issuer: ruum-server's RUUM_PUBLIC_URL, the gateway's RUUM_GATEWAY_ISSUER and the runtime
#    API's RUUM_RUNTIME_ISSUER are the same origin (without a trailing /), or called apps refuse
#    the core's Ruum-User and the runtime API refuses the core's tokens. The runtime API runs with
#    the caller network check of card RT-GATE on and has running pods.
# 2. The sandbox's own address (no SNAT or proxy between): the check wakes the app at
#    RUUM_RTAPI_HOST (a request to https://<host>/healthz) and takes its running sandbox pod. The
#    pod is found by the app's identity only (review of RT-DEPLOY, 3; decisions 0004/0005: an
#    operator tool touches only the test owner's sandbox): the platform database names the
#    tenant and app of the host (<app slug>.<tenant slug>.<apps domain>, the app's live
#    deployment, as the gateway routes it), and the pod must carry exactly those labels of the
#    runtime driver (ruum.tenant, ruum.app, ruum.env=live; an app cannot write its pod). No pod,
#    or more than one: FAIL, never another pod. Inside that pod (kubectl exec) a request with the
#    pod's own workload token to the runtime API's Service (Host ruum.internal, GET /v1/self)
#    must answer 200.
#    Then the public app-token keys (card APP-KEYS, backlog P-97): the file
#    /var/run/ruum/app-jwks.json in that sandbox must hold exactly the published user-token keys
#    (user.json of the ConfigMap ruum/ruum-runtime-api-jwks: kid and x of each key) and no private
#    member, within KEYS_WAIT seconds (a rotation reaches a running sandbox in about 2 minutes).
#    Only public values are read; a message names kids, never a key. A sandbox that an earlier
#    release started may have no file: its supervisor image is not the live server's, and the line
#    is BLOCKED, not a FAIL (the next start of the app gets the file). Only a file that is really
#    absent counts so: a published set or a file that is not a set of public keys is a FAIL.
#    And the settings of the visitor check (card APP-ENV): the app's process in that sandbox must have
#    RUUM_ISSUER, RUUM_AUDIENCE and RUUM_ENV with the values of this app's live run (the core's issuer,
#    app:<app ID>, live). Only these names are printed, never a value of the sandbox. A wrong value is a
#    FAIL with every supervisor. A sandbox that another release started (its supervisor image is not the live server's) and
#    that has none is BLOCKED, and release.sh shows that line as a warning: nothing is proven yet. A
#    sandbox that the live release started has the live image, so without the names it is a FAIL.
# 3. A copied token: the same token, copied from the sandbox through a pipe (never printed or
#    stored), sent from another pod of the sandbox shape in ruum-apps (a stand-in that the
#    driver never started, from the app's own image) must answer 401, and the runtime API must
#    log runtime_peer_refused for the stand-in's address (Kimi review of RT-DEPLOY, 1: without
#    that line the 401 may have another cause). A failed copy (either side of the pipe) or an
#    empty token is a FAIL of its own, never the 401.
# 4. No path between sandboxes: the stand-in cannot open the sandbox's own port (8080); an app
#    reaches another only through the runtime API, which checks the binding.
# 5. With RUUM_RTAPI_CALLER_HOST (testapps/node22-caller and node22-api, deployed once by the
#    person; README "The runtime API on staging"): GET https://<caller host>/rtdeploy must show
#    ruum.internal/v1/self 200, the bound API 200 with the called app's text and a Ruum-User,
#    the unbound name failing inside the sandbox (no DNS, no hosts line), and the binding check
#    of the runtime API (review of RT-DEPLOY, 2): a request to ruum.internal's address with the
#    Host of a binding the caller does not have (nobinding.hello.ruum.internal), and with its
#    binding name on an API it is not bound to (hello.nosuchapi.ruum.internal), answers 403 or
#    404, never 200 (an app chooses its own Host header). The caller's pod (found by its
#    identity, as in step 2) must have hostAliases for ruum.internal and
#    hello.hello.ruum.internal at the runtime API's Service address. Without the setting:
#    BLOCKED, and the last line says so (release.sh shows it as a warning; once the setting is
#    in secrets.env the binding path is required).
# Workload tokens are renewed (backlog T-277, run 36), so a sandbox of any age passes; a FAIL of a
# 401 names the sandbox's age only. Step 5 passes with a cold called app: the internal gateway
# holds the call while the called app wakes (card INT-COLD), and the caller's bound call waits at
# most the call's deadline (30 s) plus 5 s, once, with no retry. status.sh --checks runs steps 2 to 5 (it
# sets RUUM_STAGING_SMOKE_NODE22_READY=1, card APPS-STG; their first real run is backlog T-280).
# A 401 of the sandbox's own request names the reason the runtime API logged for it (for example
# "exp has passed"), when its log can be read (card OPS-8).
# A flaky admin tunnel (card OPS-8, ops/kube-read.sh): the stand-in pod has a fixed name, so a
# leftover of an earlier run is deleted, and read as gone, before it is made; a kubectl exec whose
# answer is a network error runs again; a read that keeps failing (the runtime API's log, the
# leftover stand-in) prints an ERROR line "(a cluster read, not a check result)", never a FAIL,
# and no success line.
# An app without a place in its space (card OPS-12, ops/app-call.sh): the check waits until an idle app
# sleeps, then goes on, or says BLOCKED with the reason and "INCOMPLETE", with no success line. An answer
# that is not the caller's page is asked for again for a short time, and a NOTE says so.
# Prints PASS/FAIL/BLOCKED/ERROR/NOTE lines and "runtime-api-check: all checks passed" when
# nothing failed (with " (binding path BLOCKED)" before the person's step). Without the runtime
# API's Service but with the app runtime: FAIL. Exit 1 on a FAIL, else 2 on an ERROR line or without a place. Writes
# nothing but the stand-in pod (deleted at once) and one request to each app; reads two rows of
# the platform database. No token or app value is printed.
set -uo pipefail
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
# shellcheck source=app-call.sh
. "$(dirname "${BASH_SOURCE[0]}")/app-call.sh"
trap kread_cleanup EXIT
NS=ruum-apps
DATA_NS=data
HOST="${RUUM_RTAPI_HOST:-}"
CALLER="${RUUM_RTAPI_CALLER_HOST:-}"
WAKE_WAIT="${RUUM_RTAPI_WAKE_WAIT:-240}"
KEYS_WAIT="${RUUM_RTAPI_KEYS_WAIT:-180}"
failed=0
pass() { app_say "PASS $*"; }
fail() { app_say "FAIL $*"; failed=1; }
blocked() { app_say "BLOCKED $*"; }
readerr=0
# unread WHAT: a cluster read that kept failing (card OPS-8): not a result about the system.
unread() { app_say "ERROR $* (a cluster read, not a check result)"; readerr=1; }
# noplace WHAT: a test app got no place in its space in the whole wait (card OPS-12). Nothing is proven,
# so this BLOCKED line, unlike the others, leaves no success line; release.sh stops and names it.
noplace() { printf 'BLOCKED %s: %s, also after %s s (no place for a test app, not a check result)\n' "$1" "$APP_BUSY_WHY" "$APP_BUSY_WAIT"; busy=1; }
binding=tested busy=0
finish() {
  if [[ $failed != 0 ]]; then echo "runtime-api-check: FAILED"
  elif [[ $busy != 0 ]]; then echo "runtime-api-check: INCOMPLETE (a test app got no place in its space: run it again when other apps of the space sleep)"; exit 2
  elif [[ $readerr != 0 ]]; then echo "runtime-api-check: INCOMPLETE (a cluster read failed, not a check result: run it again)"; exit 2
  elif [[ $binding == blocked ]]; then echo "runtime-api-check: all checks passed (binding path BLOCKED)"
  else echo "runtime-api-check: all checks passed"
  fi
  exit "$failed"
}

if ! svc="$(kubectl -n ruum get service ruum-runtime-api --ignore-not-found -o name 2>&1)"; then
  fail "cannot read the Service ruum/ruum-runtime-api: $svc"; finish
fi
if [[ -z "$svc" ]]; then
  # Without the app runtime there is nothing to call; with it, a missing runtime API fails the
  # release (Kimi review 1: a SKIP must not give the success line while apps run).
  if ! gw="$(kubectl -n ruum get deployment ruum-gateway --ignore-not-found -o name 2>&1)"; then
    fail "cannot read the Deployment ruum/ruum-gateway: $gw"
  elif [[ -n "$gw" ]]; then
    fail "the app runtime runs but the runtime API's Service ruum/ruum-runtime-api is missing (runtimeApi.enabled false or a broken deploy)"
  else
    echo "SKIP no app runtime on this cluster (no ruum-gateway): no runtime API to check"
  fi
  finish
fi

# A live release from before card RT-DEPLOY (after a rollback to it): the chart renders the
# Service, but ruum-release records no runtime API image, because that release's ruum-gateway
# image holds none (ops/deploy-chart.sh reads its label). Say so, not "a broken deploy" (review
# of RT-DEPLOY, 1); it is still no runtime API, so no success line.
if ! kubectl -n ruum get deployment ruum-runtime-api -o name >/dev/null 2>&1 &&
  [[ -z "$(kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.runtimeApi}' 2>/dev/null)" ]]; then
  fail "the live release runs no runtime API: ruum-release records no runtime API image (a release whose ruum-gateway image holds none, from before card RT-DEPLOY: expected after a rollback to it, not a broken deploy; the next release brings it back)"
  finish
fi

# 1. One issuer, the caller network setting, running pods.
envof() { # envof <deployment> <container> <name>
  kubectl -n ruum get deployment "$1" -o json 2>/dev/null |
    jq -r --arg c "$2" --arg n "$3" '.spec.template.spec.containers[] | select(.name == $c) | (.env // [])[] | select(.name == $n) | .value // empty'
}
core="$(envof ruum-server server RUUM_PUBLIC_URL)"
gw="$(envof ruum-gateway gateway RUUM_GATEWAY_ISSUER)"
rt="$(envof ruum-runtime-api runtime-api RUUM_RUNTIME_ISSUER)"
if [[ -n "$core" && "${core%/}" == "${gw%/}" && "${core%/}" == "${rt%/}" ]]; then
  pass "one issuer: the core's iss, RUUM_GATEWAY_ISSUER and RUUM_RUNTIME_ISSUER are ${core%/}"
else
  fail "the issuers differ: core '${core}', gateway '${gw}', runtime API '${rt}' (called apps would refuse the core's Ruum-User)"
fi
# The caller network setting of the runtime API (card RT-GATE), matched by the end of its name:
# tests/runtime-network.sh lets the full name appear in the staging deploy only with the value core.
callernet="$(kubectl -n ruum get deployment ruum-runtime-api -o json 2>/dev/null |
  jq -r '[.spec.template.spec.containers[] | select(.name == "runtime-api") | (.env // [])[] | select(.name | endswith("_CALLER_NETWORK"))] | map(.value // "valueFrom") | join(",")')"
[[ "$callernet" == core ]] &&
  pass "the runtime API checks the caller network (the setting is core)" ||
  fail "the runtime API's caller network setting is '${callernet}', not core"
[[ "$(envof ruum-server server RUUM_KUBE_INTERNAL_GATEWAY)" == ruum-runtime-api.ruum.svc.cluster.local:80 ]] &&
  pass "the runtime driver writes the runtime API's Service as ruum.internal (RUUM_KUBE_INTERNAL_GATEWAY)" ||
  fail "ruum-server has no RUUM_KUBE_INTERNAL_GATEWAY of the runtime API's Service"
running="$(kubectl -n ruum get pods -l app=ruum-runtime-api --field-selector=status.phase=Running -o name 2>/dev/null | wc -l | tr -d ' ')"
[[ "$running" -ge 1 ]] && pass "the runtime API runs ($running pods)" || fail "no running runtime API pod"
RT_IP="$(kubectl -n ruum get service ruum-runtime-api -o jsonpath='{.spec.clusterIP}' 2>/dev/null)"
[[ "$RT_IP" =~ ^[0-9.]+$ ]] || { fail "the runtime API's Service has no cluster address"; finish; }

# The request a pod sends: GET /v1/self (or a path) with Host ruum.internal and the token from a
# file or stdin; prints "status <code>" or "error <code>" ("error notoken" for an empty token: a
# request without one would get the 401 too). Without the egress proxy's settings,
# so the request goes straight to the address (as an app's request to ruum.internal does).
JS='const http=require("http"),fs=require("fs");
const t=(process.argv[3]==="-"?fs.readFileSync(0,"utf8"):fs.readFileSync(process.env.RUUM_TOKEN_FILE||"/var/run/ruum/token","utf8")).trim();
if(!t){console.log("error notoken");process.exit(0)}
const r=http.request({host:process.argv[1],port:Number(process.argv[2]),path:"/v1/self",headers:{host:"ruum.internal",authorization:"Bearer "+t},agent:false,timeout:10000},res=>{console.log("status "+res.statusCode);res.resume()});
r.on("timeout",()=>r.destroy(Object.assign(new Error("timeout"),{code:"ETIMEDOUT"})));
r.on("error",e=>console.log("error "+(e.code||"error")));r.end();'
# Whether a TCP port opens from the pod: prints "open", "closed" (no answer: a policy drops it)
# or "refused" (a reset).
JS_TCP='const s=require("net").connect({host:process.argv[1],port:Number(process.argv[2]),timeout:3000});
s.on("connect",()=>{console.log("open");s.destroy()});s.on("timeout",()=>{console.log("closed");s.destroy()});s.on("error",e=>console.log(e.code==="ECONNREFUSED"?"refused":"closed"));'
NOPROXY='unset HTTP_PROXY HTTPS_PROXY http_proxy https_proxy NODE_USE_ENV_PROXY'

# The app of a host, from the platform database (review of RT-DEPLOY, 3): the only trust anchor
# for which sandbox this check touches. app_of <host>: "<tenant> <app>" (two UUIDs) of the live
# app the gateway routes the host to, or empty: the gateway's own lookup function
# ruum_app_host_lookup (migration 0013), so the rule cannot drift (Kimi re-check 3). Only
# validated slugs go into SQL.
UUID_RE='[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
SLUG_RE='^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
APPS_DOMAIN="$(envof ruum-server server RUUM_APPS_DOMAIN)"
primary="$(kubectl -n "$DATA_NS" get cluster pg -o jsonpath='{.status.currentPrimary}' 2>/dev/null)"
app_of() {
  local h="$1" rest a t out
  [[ -n "$APPS_DOMAIN" && "$h" == *".$APPS_DOMAIN" && "$primary" =~ ^pg-[0-9]+$ ]] || return 0
  rest="${h%".$APPS_DOMAIN"}"
  a="${rest%%.*}" t="${rest#*.}"
  [[ "$a" =~ $SLUG_RE && "$t" =~ $SLUG_RE ]] || return 0
  out="$(kubectl -n "$DATA_NS" exec "$primary" -c postgres -- psql -U postgres -d ruum -tAX -c \
    "select tenant_id || ' ' || app_id from ruum_app_host_lookup('$t', '$a')" 2>/dev/null)"
  [[ "$out" =~ ^$UUID_RE\ $UUID_RE$ ]] && echo "$out"
}
# pod_of <tenant> <app>: the name of the one running, ready live pod with exactly those driver
# labels; empty when there is none, MANY when more than one, ERR when the list cannot be read.
pod_of() {
  local json
  json="$(kubectl -n $NS get pods -l "ruum.managed=ruum-runtime,ruum.tenant=$1,ruum.app=$2,ruum.env=live" -o json 2>/dev/null)" || { echo ERR; return; }
  jq -r --arg t "$1" --arg a "$2" '[.items[] | select(.status.phase == "Running" and .metadata.deletionTimestamp == null
      and .metadata.labels["ruum.tenant"] == $t and .metadata.labels["ruum.app"] == $a and .metadata.labels["ruum.env"] == "live")
      | select(any(.status.containerStatuses[]?; .name == "app" and .ready == true))]
    | if length == 0 then "" elif length > 1 then "MANY" else .[0].metadata.name end' <<<"$json" 2>/dev/null || echo ERR
}

# 2. The sandbox's own address. It needs a running node22 sandbox, so it waits for the same switch
#    as ops/smoke-apps.sh: while node22 apps are off on staging (decision 0008-5) there is no
#    sandbox to prove the gate with, and the rest is BLOCKED, not failed.
if [[ "${RUUM_STAGING_SMOKE_NODE22_READY:-}" != 1 ]]; then
  blocked "sandbox checks: node22 apps are off on staging (decision 0008-5; README \"node22 apps on staging\", then RUUM_STAGING_SMOKE_NODE22_READY=1): the runtime API is deployed but its sandbox gate is unproven on the cluster"
  binding=blocked
  finish
fi
if [[ -z "$HOST" ]]; then
  fail "no public node22 app to test with (RUUM_RTAPI_HOST; status.sh takes STG_SMOKE_NODE22_HOST): the runtime API is deployed but unproven"
  finish
fi
ids="$(app_of "$HOST")"
[[ -n "$ids" ]] || { fail "the platform database names no live app for $HOST (apps domain '${APPS_DOMAIN}', data cluster primary '${primary}'): no sandbox to test with"; finish; }
pod="" waits=0
deadline=$(( $(date +%s) + WAKE_WAIT ))
while [[ -z "$pod" && $(date +%s) -lt $deadline ]]; do
  app_call 20 "https://$HOST/healthz"
  # shellcheck disable=SC2086 # two UUIDs
  pod="$(pod_of $ids)"
  [[ -z "$pod" ]] || break
  # No place in the space: a longer wait, once (card OPS-12).
  if [[ $waits == 0 && "$(app_state "$APP_CODE" "$APP_BODY")" == busy ]]; then
    app_busy_note "https://$HOST/healthz"
    waits=1 deadline=$(( $(date +%s) + APP_BUSY_WAIT ))
  fi
  sleep 5
done
if [[ -z "$pod" && "$(app_state "$APP_CODE" "$APP_BODY")" == busy ]]; then
  noplace "the sandbox checks: the app at $HOST did not start"
  finish
fi
case "$pod" in
  "") fail "no running sandbox pod of the app at $HOST in $WAKE_WAIT s after a request to https://$HOST/healthz"; finish ;;
  MANY) fail "more than one running sandbox pod of the app at $HOST: the check takes exactly one"; finish ;;
  ERR) fail "cannot list the sandbox pods of the app at $HOST"; finish ;;
esac
# The pod's address and image decide steps 2 to 4: a read that keeps failing (or answers nothing)
# is an ERROR line, never the FAIL of a stand-in without an image (review of card OPS-8).
if ! pod_ip="$(kread --nonempty kubectl -n $NS get pod "$pod" -o jsonpath='{.status.podIP}')"; then
  unread "could not read the address of the sandbox $pod, so the runtime API checks of steps 2 to 4 did not run: $(kread_err)"
  finish
fi
# The sandbox's age, for the message of a 401 (card INT-COLD: workload tokens are renewed since
# backlog T-277, so an old sandbox is no reason to fail; the age is a fact for the person only).
age=$(( $(date +%s) - $(date -d "$(kubectl -n $NS get pod "$pod" -o jsonpath='{.status.startTime}')" +%s 2>/dev/null || date +%s) ))
aged=" (the sandbox $pod started ${age}s ago)"
if ! image="$(kread --nonempty kubectl -n $NS get pod "$pod" -o jsonpath='{.spec.containers[?(@.name=="app")].image}')"; then
  unread "could not read the image of the sandbox $pod, so the runtime API checks of steps 2 to 4 did not run: $(kread_err)"
  finish
fi
# refusal_reasons SINCE PEER: the reasons the runtime API logged since SINCE for a refused
# credential ("a credential was refused", status 401) and for a runtime_peer_refused of the
# address PEER, distinct, joined by "; " (card OPS-8). Its log is JSON (tracing's json format);
# a text line counts too. Exit 1 when the log could not be read.
refusal_reasons() {
  local log
  log="$(kread kubectl -n ruum logs -l app=ruum-runtime-api --since-time="$1" --tail=-1 --prefix=false)" || return 1
  {
    jq -Rr --arg peer "$2" 'fromjson? | select(type == "object") | (.fields // {}) as $f
      | if $f.message == "a credential was refused" then $f.reason
        elif $f.event == "runtime_peer_refused" and (($f.peer // "") | tostring) == $peer then "the caller network check: \($f.reason)"
        else empty end | select(. != null) | tostring' <<<"$log" 2>/dev/null || true
    { grep -F 'a credential was refused' <<<"$log" | grep -v '^[[:space:]]*{' | sed -nE 's/.*reason="([^"]*)".*/\1/p'; } || true
  } | awk 'NF && !seen[$0]++ { printf "%s%s", (n++ ? "; " : ""), $0 }'
}
# in_sandbox MARK COMMAND...: kubectl exec in the sandbox's app container; prints the line of its output
# that has the form of the answer (MARK, a regular expression for a whole line), wherever it stands: the
# output has kubectl's and the program's standard error too, before or after the answer (release run 46:
# a warning of Node came after it, and the check said that it could not read the settings; card OPS-12).
# Two different answers are none, in any order. Without an answer it prints the network error of the admin tunnel, or
# else the last line. Run again while the output is a network error (card OPS-8). The exit status is the
# command's.
in_sandbox() {
  local mark="$1" out rc=0 found
  shift
  out="$(knet kubectl -n $NS exec "$pod" -c app -- "$@")" || rc=$?
  out="${out//$'\r'/}"
  found="$(grep -E -- "^($mark)\$" <<<"$out" | sort -u)"
  if [[ "$found" == *$'\n'* ]]; then echo "two different answers"
  elif [[ -n "$found" ]]; then printf '%s\n' "$found"
  elif net_error "$out"; then grep -Ei -- "$KUBE_NET_RE" <<<"$out" | tail -n 1
  else tail -n 1 <<<"$out"; fi
  return "$rc"
}
since_self="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
got="$(in_sandbox 'status [0-9]{3}|error [A-Za-z0-9_]+' sh -c "$NOPROXY; exec node -e \"\$0\" \"\$1\" \"\$2\" file" "$JS" "$RT_IP" 80)"
# The sandbox listens on its port (a control for step 4: a closed port there is the policy's).
listen="$(in_sandbox 'open|closed|refused' sh -c "$NOPROXY; exec node -e \"\$0\" \"\$1\" \"\$2\"" "$JS_TCP" "$pod_ip" 8080)"
if [[ "$got" == "status 200" ]]; then
  pass "a sandbox's own token from its own pod passes the runtime API ($pod: the runtime API sees the pod's address)"
elif net_error "$got"; then
  unread "could not send the sandbox's own request through kubectl exec in $pod: $got"
else
  why=""
  if [[ "$got" == "status 401" ]]; then
    # The runtime API's logged reason (card OPS-8), for example "exp has passed" (T-277).
    sleep 2
    if reasons="$(refusal_reasons "$since_self" "$pod_ip")"; then
      [[ -z "$reasons" ]] && why=" (the runtime API logged no reason for it)" || why=" (the runtime API logged: $reasons)"
    else
      why=" (the runtime API's log could not be read for its reason: $(kread_err))"
    fi
  fi
  fail "a sandbox's own request to the runtime API answered '$got', want 'status 200' ($pod; a SNAT, proxy or key mismatch refuses every request)$why$([[ "$got" == "status 401" ]] && printf '%s' "$aged")"
fi

# The public app-token keys of the sandbox (card APP-KEYS). key_ids: "kid x" of each key, sorted,
# one per line; nothing for a text that is not a list of Ed25519 public keys, by the rules of the
# server (crates/ruum-core/src/runtime/app_keys.rs) and the SDK (sdk/node/packages/app/src/keys.ts).
key_ids() {
  jq -r 'if (.keys | type) == "array" and (.keys | length) > 0 and (.keys | length) <= 16 and all(.keys[]; .kty == "OKP" and .crv == "Ed25519"
      and (.alg == "EdDSA" or (has("alg") | not)) and (.use == "sig" or (has("use") | not)) and (has("ruum_dev") | not)
      and (.kid | type) == "string" and (.kid | test("\\A[A-Za-z0-9_-]{1,128}\\z"))
      and (.x | type) == "string" and (.x | test("\\A[A-Za-z0-9_-]{43}\\z")))
    then .keys[] | "\(.kid) \(.x)" else empty end' 2>/dev/null | sort
}
has_private() { jq -e '[.. | objects | has("d")] | any' >/dev/null 2>&1; }
# Prints the file of the sandbox. No file is an exit status of its own, never a text: the app can
# write any text into its file.
NO_KEY_FILE=44
JWKS_CAT="f=/var/run/ruum/app-jwks.json; if [ -e \"\$f\" ] || [ -L \"\$f\" ]; then printf 'app-jwks '; tr -d '\\n' <\"\$f\"; echo; else exit $NO_KEY_FILE; fi"
# Whether another release started the sandbox (the one before, or after a rollback the newer one): its supervisor image is not the live server's. Exit 0
# yes, 1 no, 2 when it cannot be read (an ERROR line is printed).
other_release() {
  local live_sup pod_sup
  live_sup="$(envof ruum-server server RUUM_KUBE_SUPERVISOR_IMAGE)"
  if ! pod_sup="$(kread --nonempty kubectl -n $NS get pod "$pod" -o jsonpath='{.spec.initContainers[?(@.name=="ruum-supervisor")].image}')"; then
    unread "could not read the supervisor image of the sandbox $pod: $(kread_err)"
    return 2
  fi
  [[ -n "$live_sup" && "$pod_sup" != "$live_sup" ]]
}
kids_of() { awk '{ printf "%s%s", (NR > 1 ? "," : ""), $1 }' <<<"$1"; }
deadline=$(( $(date +%s) + KEYS_WAIT ))
while :; do
  keys_state="" have=""
  if ! want="$(kread --nonempty kubectl -n ruum get configmap ruum-runtime-api-jwks -o jsonpath='{.data.user\.json}')"; then
    keys_state=unread; break
  fi
  if has_private <<<"$want"; then keys_state=published-private; break; fi
  want="$(key_ids <<<"$want")"
  [[ -n "$want" ]] || { keys_state=published-invalid; break; }
  file_rc=0
  file="$(in_sandbox 'app-jwks .*' sh -c "$JWKS_CAT")" || file_rc=$?
  # Only a line without the mark can be an error of the tunnel: the app writes the rest of a marked line.
  if [[ "$file" != "app-jwks "* ]] && net_error "$file"; then keys_state=net; break; fi
  file="${file#app-jwks }"
  if has_private <<<"$file"; then keys_state=private; break; fi
  # No file: only a new start brings one, so there is nothing to wait for.
  [[ $file_rc != "$NO_KEY_FILE" ]] || { keys_state=none; break; }
  have="$(key_ids <<<"$file")"
  # The supervisor renames a complete file into place, so a bad one is never half written.
  [[ -n "$have" ]] || { keys_state=invalid; break; }
  [[ "$have" == "$want" ]] && { keys_state=same; break; }
  (( $(date +%s) < deadline )) || { keys_state=other; break; }
  sleep 10
done
case "$keys_state" in
  same) pass "the sandbox $pod has the published app-token keys ($(kids_of "$want")), public members only" ;;
  unread) unread "could not read the published user-token keys (ConfigMap ruum/ruum-runtime-api-jwks): $(kread_err)" ;;
  net) unread "could not read the app-token keys through kubectl exec in $pod: $file" ;;
  published-private) fail "the published user-token keys (ConfigMap ruum/ruum-runtime-api-jwks) have a private member: rotate STG_GATEWAY_TOKEN_KEY" ;;
  published-invalid) fail "the published user-token keys (user.json of the ConfigMap ruum/ruum-runtime-api-jwks) are not a set of Ed25519 public keys: run the platform step (k8s/apply.sh) again" ;;
  invalid) fail "the app-token key file of the sandbox $pod (/var/run/ruum/app-jwks.json) cannot be read or is not a set of Ed25519 public keys: its app cannot check a visitor" ;;
  private) fail "the app-token key file of the sandbox $pod has a private member: rotate STG_GATEWAY_TOKEN_KEY" ;;
  other) fail "the sandbox $pod has the app-token keys $(kids_of "$have"), want the published $(kids_of "$want"), also after $KEYS_WAIT s: its app refuses visitors after a key rotation" ;;
  none)
    if other_release; then
      blocked "the app-token keys: an earlier release started the sandbox $pod (another supervisor image), so it has no key file; the next start of the app gets it"
    elif [[ $? == 1 ]]; then
      fail "the sandbox $pod has no app-token key file (/var/run/ruum/app-jwks.json): its app cannot check a visitor"
    fi ;;
esac

# The settings of the visitor check (card APP-ENV). The supervisor gives them to the app's process, not
# to the container, so the environment of a kubectl exec has none. The supervisor is PID 1 and starts one
# process, the app, so the app is the lowest PID whose parent is 1 (a later one is an orphan that PID 1
# took over). Only that process counts: another one with other values, or with the right ones, proves
# nothing about the app. The right values come from here, never from the sandbox: the core's issuer, and
# the app that the platform database names for the host (its live audience). The answer has names only: NAME
# (no value) or wrong:NAME.
JS_ENV='const fs=require("fs"),proc="/proc/",want={RUUM_ISSUER:process.argv[1],RUUM_AUDIENCE:process.argv[2],RUUM_ENV:"live"};
const read=(p,f)=>{try{return fs.readFileSync(proc+p+"/"+f,"utf8")}catch(x){return ""}};
const app=fs.readdirSync(proc).filter(p=>/^[0-9]+$/.test(p)).sort((a,b)=>a-b).find(p=>/^PPid:\s+1$/m.test(read(p,"status")));
const env=app?read(app,"environ"):"";
if(!env)console.log("unread visitor-env");else{const v=env.split("\0"),bad=[];
for(const n in want){const s=v.find(s=>s.startsWith(n+"=")&&s.length>n.length+1);if(!s)bad.push(n);else if(s.slice(n.length+1)!==want[n])bad.push("wrong:"+n)}
console.log("visitor-env "+bad.join(","))}'
missing="$(in_sandbox 'visitor-env.*|unread visitor-env' sh -c "$NOPROXY; exec node -e \"\$0\" \"\$1\" \"\$2\"" "$JS_ENV" "${core%/}" "app:${ids#* }")"
if [[ "$missing" == "visitor-env " || "$missing" == "visitor-env" ]]; then
  pass "the app in the sandbox $pod has RUUM_ISSUER, RUUM_AUDIENCE and RUUM_ENV of this app's live run"
elif net_error "$missing"; then
  unread "could not look for the settings of the visitor check through kubectl exec in $pod: $missing"
elif [[ ! "$missing" =~ ^visitor-env\ (wrong:)?[A-Z_]+(,(wrong:)?[A-Z_]+)*$ ]]; then
  fail "the settings of the visitor check could not be read in the sandbox $pod"
elif [[ "$missing" == *wrong:* ]]; then
  # No release sets a wrong value, so this is a fault with every supervisor.
  fail "the app in the sandbox $pod has not the settings of the visitor check of its live run (${missing#* }; without 'wrong:' there is no value): it refuses its visitors, jobs and app calls, or accepts another app's"
elif other_release; then
  blocked "the settings of the visitor check are not proven: another release started the sandbox $pod (another supervisor image), and its app has no ${missing#* }. After the next start of the app run this check again: it fails when the live release does not set them"
elif [[ $? == 1 ]]; then
  fail "the app in the sandbox $pod has no ${missing#* }: it refuses every visitor, job and app call"
fi

# 3./4. The copied token from a stand-in of the sandbox shape (the admission rules of ruum-apps:
# gVisor, ruum-sandbox, the supervisor init container that mounts only ruum-bin, the one
# projected token). The token goes from the sandbox's file through the pipe to the stand-in's
# stdin; it is never printed or written.
since="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
# The stand-in's own address: under gVisor os.networkInterfaces() may list no outside IPv4 (the
# run 36 release saw 'unknown'), so the kubelet's /etc/hosts line of the pod's hostname is the
# fallback (it holds the pod IP).
JS_ADDR='const os=require("os");const a=Object.values(os.networkInterfaces()).flat().find(i=>i.family==="IPv4"&&!i.internal);let ip=a?a.address:"";if(!ip){try{const h=os.hostname();const l=require("fs").readFileSync("/etc/hosts","utf8").split("\n").map(x=>x.trim().split(/\s+/)).find(f=>f.length>1&&f.slice(1).includes(h)&&/^[0-9.]+$/.test(f[0])&&f[0]!=="127.0.0.1");if(l)ip=l[0];}catch(e){}}console.log("addr "+ip);'
# The address line comes after the token request: kubectl run -i attaches only after the container
# started, so a line printed before the first read of stdin is lost (run 36 release: 'unknown').
standin_cmd="$NOPROXY; node -e '$JS' $RT_IP 80 -; node -e '$JS_ADDR'; node -e '$JS_TCP' $pod_ip 8080"
spec="$(jq -cn --arg img "$image" --arg cmd "$standin_cmd" '{spec: {
  restartPolicy: "Never", runtimeClassName: "gvisor", serviceAccountName: "ruum-sandbox", automountServiceAccountToken: false,
  securityContext: { runAsNonRoot: true, runAsUser: 65534, runAsGroup: 65534, seccompProfile: { type: "RuntimeDefault" } },
  volumes: [{name: "ruum-bin", emptyDir: {medium: "Memory"}},
    {name: "ruum-id", projected: {sources: [{serviceAccountToken: {path: "token", audience: "ruum-supervisor", expirationSeconds: 600}}]}}],
  containers: [{ name: "standin", image: $img, command: ["sh", "-c", $cmd], stdin: true, stdinOnce: true,
    resources: { requests: { cpu: "50m", memory: "64Mi" }, limits: { memory: "128Mi" } },
    securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } },
    volumeMounts: [{name: "ruum-bin", mountPath: "/ruum/bin", readOnly: true}, {name: "ruum-id", mountPath: "/ruum/id", readOnly: true}] }]
}} | .spec.initContainers = [.spec.containers[0] | .name = "ruum-supervisor" | .command = ["true"] | del(.stdin, .stdinOnce) | .volumeMounts = [{name: "ruum-bin", mountPath: "/ruum/bin"}]]')"
if ! pod_gone $NS rtapi-standin; then
  unread "could not remove a leftover stand-in pod $NS/rtapi-standin (the cleanup of an earlier run was lost), so the copied-token and sandbox path checks did not run: $(kread_err)"
  finish
fi
# The exit status of both sides of the pipe comes back as the last line (Kimi review of
# RT-DEPLOY, 1): a copy that failed must never pass as the 401 of an empty token.
out="$(kubectl -n $NS exec "$pod" -c app -- cat /var/run/ruum/token 2>/dev/null |
  kubectl -n $NS run rtapi-standin --image="$image" --restart=Never --rm -i --quiet --overrides="$spec" 2>&1
  echo "pipe ${PIPESTATUS[0]} ${PIPESTATUS[1]}")"
kread kubectl -n $NS delete pod rtapi-standin --ignore-not-found --wait=false >/dev/null || true
pipe="$(awk '$1 == "pipe" {print $2 " " $3}' <<<"$out" | tail -n 1)"
standin_ip="$(awk '$1 == "addr" {print $2}' <<<"$out" | head -n 1)"
answer="$(grep -E '^(status|error) ' <<<"$out" | head -n 1)"
tcp="$(grep -Ex 'open|closed|refused' <<<"$out" | head -n 1)"
# The pipe is not run again (it carries a token and is not idempotent). When it failed with a
# network error of the admin tunnel, what it did not answer is an ERROR line, not a FAIL (review
# of card OPS-8). An answer it did give still counts: a copied token that is not refused is a
# FAIL also then, and an ERROR never passes.
pipe_net=0
[[ "$pipe" == "0 0" ]] || ! net_error "$out" || pipe_net=1
if [[ "$pipe" != "0 0" && "$answer" == "status "* && "$answer" != "status 401" ]]; then
  fail "the copied token from another pod answered '$answer', want 'status 401' (the token copy also failed: exit status of the copy and the stand-in '$pipe')"
elif [[ $pipe_net == 1 ]]; then
  unread "the token copy to the stand-in lost the admin tunnel (exit status of the copy and the stand-in: '$pipe'), so the copied-token check is unproven: $(grep -Ei -- "$KUBE_NET_RE" <<<"$out" | tail -n 1)"
elif [[ "$pipe" != "0 0" ]]; then
  fail "the token copy to the stand-in failed (exit status of the copy and the stand-in: '${pipe:-none}'): the copied-token check is unproven"
elif [[ "$answer" == "error notoken" ]]; then
  fail "the stand-in got an empty token from the sandbox $pod: the copied-token check is unproven"
elif [[ "$answer" == "status 401" ]]; then
  pass "the same token copied to another pod in ruum-apps is refused (401)"
else
  fail "the copied token from another pod answered '${answer:-nothing}', want 'status 401' (the stand-in's output had $(wc -l <<<"$out" | tr -d ' ') lines)"
fi
# The 401 must be the peer check's: the runtime API logs runtime_peer_refused with the address.
# The last grep reads the whole stream (no -q): with pipefail, an early exit would break the
# pipe of kubectl logs and turn a found line into a failure (Kimi re-check 2).
# A log read that failed is not a missing line: only when no read of the six succeeded is it an
# ERROR line (card OPS-8).
peer_logged=0 log_read=0
if [[ "$standin_ip" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]]; then
  ip_re="${standin_ip//./\\.}"
  for _ in 1 2 3 4 5 6; do
    if rtlog="$(kubectl -n ruum logs -l app=ruum-runtime-api --since-time="$since" --tail=-1 --prefix=false 2>"$KREAD_ERR")"; then
      log_read=1
      if grep -F 'runtime_peer_refused' <<<"$rtlog" | grep -E "peer[\":= ]+$ip_re([^0-9.]|\$)" >/dev/null; then
        peer_logged=1; break
      fi
    fi
    sleep 2
  done
else
  log_read=1
fi
if [[ $peer_logged == 1 ]]; then
  pass "the runtime API logged runtime_peer_refused for the stand-in's address $standin_ip (the peer check refused it)"
elif [[ $pipe_net == 1 ]]; then
  unread "the stand-in lost the admin tunnel, so the runtime_peer_refused line of its address '${standin_ip:-unknown}' is unproven"
elif [[ $log_read == 0 ]]; then
  unread "could not read the runtime API's log for the runtime_peer_refused line of the stand-in's address $standin_ip: $(kread_err)"
else
  fail "no runtime_peer_refused line of the runtime API names the stand-in's address '${standin_ip:-unknown}': the 401 is not shown to be the peer check's$([[ "$answer" == "status 401" ]] && printf '%s' "$aged")"
fi
if net_error "$listen"; then
  unread "could not open the sandbox's own port through kubectl exec in $pod: $listen"
elif [[ "$listen" != open ]]; then
  fail "the sandbox $pod does not answer on its own port $pod_ip:8080 ('${listen:-no answer}'): the path between sandboxes is unproven"
elif [[ "$tcp" == closed || "$tcp" == refused ]]; then
  pass "another pod in ruum-apps cannot open the sandbox's port ($pod_ip:8080, $tcp; the sandbox itself answers there): no path between sandboxes"
elif [[ -z "$tcp" && $pipe_net == 1 ]]; then
  unread "the stand-in lost the admin tunnel before it tried the sandbox's port $pod_ip:8080, so the path between sandboxes is unproven"
else
  fail "another pod in ruum-apps got '${tcp:-no answer}' for the sandbox's port $pod_ip:8080, want closed or refused"
fi

# 5. An app that calls a bound API (DNS by hostAliases, the binding path).
if [[ -z "$CALLER" ]]; then
  blocked "the binding path: no caller app (RUUM_RTAPI_CALLER_HOST; status.sh takes STG_SMOKE_RTAPI_CALLER_HOST): the person deploys testapps/node22-api and node22-caller once (README \"The runtime API on staging\")"
  binding=blocked
  finish
fi
# The caller's page waits for its five calls: the bound call at most 35 s (the call's deadline of
# 30 s while a cold called app wakes, card INT-COLD), the others at most 10 s each.
# rtdeploy_answer: the judge of app_ask. A page of the caller counts, whatever its results are, but one
# whose bound call says that the called app has no place or still starts says nothing about the binding.
# caller_page: the body is the caller's page: exactly one JSON object with its field "bound".
caller_page() { jq -se 'length == 1 and (.[0] | type == "object" and has("bound"))' >/dev/null 2>&1 <<<"$APP_BODY"; }
rtdeploy_answer() {
  if [[ "$APP_CODE" != 200 ]] || ! caller_page; then app_state "$APP_CODE" "$APP_BODY"; return; fi
  local inner
  inner="$(app_state "$(jq -r '.bound.status // empty' <<<"$APP_BODY")" "$(jq -r '.bound.body // "" | tostring' <<<"$APP_BODY")")"
  [[ "$inner" == other ]] && echo ok || echo "$inner"
}
app_rc=0
app_ask 90 "https://$CALLER/rtdeploy" rtdeploy_answer || app_rc=$?
body="$APP_BODY"
if [[ $app_rc == 3 ]]; then
  noplace "the binding path: the caller at $CALLER or the app that it calls did not start"
  finish
elif [[ $app_rc != 0 ]] && ! caller_page; then
  fail "https://$CALLER/rtdeploy did not answer JSON in $APP_RETRY_WAIT s (HTTP $APP_CODE; is testapps/node22-caller deployed there?)"
  finish
fi
[[ "$(jq -r '.self.status // .self.error' <<<"$body")" == 200 ]] && pass "the caller reaches ruum.internal by its hosts line (GET /v1/self 200)" ||
  fail "the caller's GET http://ruum.internal/v1/self: $(jq -c .self <<<"$body")"
# The address is the app's own word: it is compared, and the PASS line has the text from here.
BOUND=http://hello.hello.ruum.internal
jq -e --arg want "$BOUND" '.binding_address == $want and .bound.status == 200 and (.bound.body | fromjson? | .app == "ruum-rtdeploy-api" and .ruum_user == true)' >/dev/null 2>&1 <<<"$body" &&
  pass "the caller reaches the bound API through the internal gateway ($BOUND: 200, with a Ruum-User)" ||
  fail "the caller's call of the bound API: $(jq -c '{binding_address, bound: {status: .bound.status, error: .bound.error}}' <<<"$body")"
[[ "$(jq -r '.unbound.error // empty' <<<"$body")" =~ ^(ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ETIMEDOUT)$ ]] &&
  pass "a name that no binding gives does not resolve in the sandbox ($(jq -r .unbound.error <<<"$body"))" ||
  fail "the caller's call of an unbound name: $(jq -c .unbound <<<"$body") (want a resolution error)"
# The binding check itself (review of RT-DEPLOY, 2): the caller reaches ruum.internal's address
# anyway and chooses its Host, so the runtime API must refuse a binding the caller does not have.
for k in forged_binding forged_api; do
  [[ "$(jq -r --arg k "$k" '.[$k].status // empty' <<<"$body")" =~ ^(403|404)$ ]] &&
    pass "the runtime API refuses a Host that no binding of the caller gives ($k: $(jq -r --arg k "$k" '.[$k].status' <<<"$body"))" ||
    fail "the caller's request to ruum.internal's address with a Host it has no binding for ($k): $(jq -c --arg k "$k" '.[$k]' <<<"$body") (want 403 or 404)"
done
cids="$(app_of "$CALLER")"
# shellcheck disable=SC2086 # two UUIDs
if [[ -z "$cids" ]]; then cpod=""; else cpod="$(pod_of $cids)"; fi
if [[ -z "$cids" ]]; then
  fail "the platform database names no live app for $CALLER"
elif [[ -z "$cpod" || "$cpod" == MANY || "$cpod" == ERR ]]; then
  fail "the caller app at $CALLER has no single running sandbox pod ('${cpod:-none}')"
else
  aliases="$(kubectl -n $NS get pod "$cpod" -o json | jq -c '[.spec.hostAliases[]? | {ip, hostnames}]')"
  jq -e --arg ip "$RT_IP" '(map(select(.hostnames | index("ruum.internal"))) | length == 1 and .[0].ip == $ip) and (map(select(.hostnames | index("hello.hello.ruum.internal"))) | .[0].ip == $ip)' >/dev/null <<<"$aliases" &&
    pass "the caller's pod $cpod has hostAliases ruum.internal and hello.hello.ruum.internal at the runtime API's Service ($RT_IP)" ||
    fail "the caller's pod $cpod has hostAliases $aliases, want ruum.internal and hello.hello.ruum.internal at $RT_IP"
fi
finish
