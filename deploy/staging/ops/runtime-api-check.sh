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
#    RUUM_RTAPI_HOST (a request to https://<host>/healthz) and takes its running sandbox pod. Inside
#    that pod (kubectl exec) a request with the pod's own workload token to the runtime API's
#    Service (Host ruum.internal, GET /v1/self) must answer 200.
# 3. A copied token: the same token, copied from the sandbox through a pipe (never printed or
#    stored), sent from another pod of the sandbox shape in ruum-apps (a stand-in that the
#    driver never started, from the app's own image) must answer 401, and the runtime API logs
#    runtime_peer_refused for the stand-in's address (a NOTE when the log line is not found:
#    the 401 decides).
# 4. No path between sandboxes: the stand-in cannot open the sandbox's own port (8080); an app
#    reaches another only through the runtime API, which checks the binding.
# 5. With RUUM_RTAPI_CALLER_HOST (testapps/node22-caller and node22-api, deployed once by the
#    person; README "The runtime API on staging"): GET https://<caller host>/rtdeploy must show
#    ruum.internal/v1/self 200, the bound API 200 with the called app's text and a Ruum-User,
#    and the unbound name failing inside the sandbox (no DNS, no hosts line); the caller's pod
#    must have hostAliases for ruum.internal and hello.hello.ruum.internal at the runtime API's
#    Service address. Without the setting: BLOCKED, and the last line says so (release.sh shows
#    it as a warning; once the setting is in secrets.env the binding path is required).
# Prints PASS/FAIL/BLOCKED/NOTE lines and "runtime-api-check: all checks passed" when nothing
# failed (with " (binding path BLOCKED)" before the person's step). Without the runtime API's
# Service but with the app runtime: FAIL. Exit 1 on a FAIL. Writes nothing but the stand-in pod (deleted at once) and one
# request to each app. No token or app value is printed.
set -uo pipefail
NS=ruum-apps
HOST="${RUUM_RTAPI_HOST:-}"
CALLER="${RUUM_RTAPI_CALLER_HOST:-}"
WAKE_WAIT="${RUUM_RTAPI_WAKE_WAIT:-240}"
failed=0
pass() { printf 'PASS %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*"; failed=1; }
blocked() { printf 'BLOCKED %s\n' "$*"; }
note() { printf 'NOTE %s\n' "$*"; }
binding=tested
finish() {
  if [[ $failed != 0 ]]; then echo "runtime-api-check: FAILED"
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
# file or stdin; prints "status <code>" or "error <code>". Without the egress proxy's settings,
# so the request goes straight to the address (as an app's request to ruum.internal does).
JS='const http=require("http"),fs=require("fs");
const t=(process.argv[3]==="-"?fs.readFileSync(0,"utf8"):fs.readFileSync(process.env.RUUM_TOKEN_FILE||"/var/run/ruum/token","utf8")).trim();
const r=http.request({host:process.argv[1],port:Number(process.argv[2]),path:"/v1/self",headers:{host:"ruum.internal",authorization:"Bearer "+t},agent:false,timeout:10000},res=>{console.log("status "+res.statusCode);res.resume()});
r.on("timeout",()=>r.destroy(Object.assign(new Error("timeout"),{code:"ETIMEDOUT"})));
r.on("error",e=>console.log("error "+(e.code||"error")));r.end();'
# Whether a TCP port opens from the pod: prints "open", "closed" (no answer: a policy drops it)
# or "refused" (a reset).
JS_TCP='const s=require("net").connect({host:process.argv[1],port:Number(process.argv[2]),timeout:3000});
s.on("connect",()=>{console.log("open");s.destroy()});s.on("timeout",()=>{console.log("closed");s.destroy()});s.on("error",e=>console.log(e.code==="ECONNREFUSED"?"refused":"closed"));'
NOPROXY='unset HTTP_PROXY HTTPS_PROXY http_proxy https_proxy NODE_USE_ENV_PROXY'

# 2. The sandbox's own address.
if [[ -z "$HOST" ]]; then
  fail "no public node22 app to test with (RUUM_RTAPI_HOST; status.sh takes STG_SMOKE_NODE22_HOST): the runtime API is deployed but unproven"
  finish
fi
pod=""
deadline=$(( $(date +%s) + WAKE_WAIT ))
while [[ -z "$pod" && $(date +%s) -lt $deadline ]]; do
  curl -s -o /dev/null --max-time 20 "https://$HOST/healthz" || true
  pod="$(kubectl -n $NS get pods -l ruum.env=live --field-selector=status.phase=Running -o json 2>/dev/null |
    jq -r '[.items[] | select(.metadata.deletionTimestamp == null) | select(any(.status.containerStatuses[]?; .name == "app" and .ready == true))] | sort_by(.status.startTime) | last | .metadata.name // empty')"
  [[ -n "$pod" ]] || sleep 5
done
[[ -n "$pod" ]] || { fail "no running sandbox pod in $WAKE_WAIT s after a request to https://$HOST/healthz"; finish; }
pod_ip="$(kubectl -n $NS get pod "$pod" -o jsonpath='{.status.podIP}')"
# A workload token lives 15 minutes and ruum-server renews none yet (wiring.rs, card I-4): an
# older pod's token may have run out, and its 401 would not be about the address.
age=$(( $(date +%s) - $(date -d "$(kubectl -n $NS get pod "$pod" -o jsonpath='{.status.startTime}')" +%s 2>/dev/null || date +%s) ))
(( age < 840 )) || note "the sandbox $pod started ${age}s ago: its workload token may have run out (15 minutes, no renewal yet)"
image="$(kubectl -n $NS get pod "$pod" -o jsonpath='{.spec.containers[?(@.name=="app")].image}')"
got="$(kubectl -n $NS exec "$pod" -c app -- sh -c "$NOPROXY; exec node -e \"\$0\" \"\$1\" \"\$2\" file" "$JS" "$RT_IP" 80 2>&1 | tail -n 1)"
# The sandbox listens on its port (a control for step 4: a closed port there is the policy's).
listen="$(kubectl -n $NS exec "$pod" -c app -- node -e "$JS_TCP" "$pod_ip" 8080 2>&1 | tail -n 1)"
[[ "$got" == "status 200" ]] &&
  pass "a sandbox's own token from its own pod passes the runtime API ($pod: the runtime API sees the pod's address)" ||
  fail "a sandbox's own request to the runtime API answered '$got', want 'status 200' ($pod; a SNAT, proxy or key mismatch refuses every request)"

# 3./4. The copied token from a stand-in of the sandbox shape (the admission rules of ruum-apps:
# gVisor, ruum-sandbox, the supervisor init container that mounts only ruum-bin, the one
# projected token). The token goes from the sandbox's file through the pipe to the stand-in's
# stdin; it is never printed or written.
since="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
JS_ADDR='const a=Object.values(require("os").networkInterfaces()).flat().find(i=>i.family==="IPv4"&&!i.internal);console.log("addr "+(a?a.address:""));'
standin_cmd="$NOPROXY; node -e '$JS_ADDR'; node -e '$JS' $RT_IP 80 -; node -e '$JS_TCP' $pod_ip 8080"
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
kubectl -n $NS delete pod rtapi-standin --ignore-not-found --wait=true >/dev/null 2>&1
out="$(kubectl -n $NS exec "$pod" -c app -- cat /var/run/ruum/token 2>/dev/null |
  kubectl -n $NS run rtapi-standin --image="$image" --restart=Never --rm -i --quiet --overrides="$spec" 2>&1)"
kubectl -n $NS delete pod rtapi-standin --ignore-not-found --wait=false >/dev/null 2>&1
standin_ip="$(awk '$1 == "addr" {print $2}' <<<"$out" | head -n 1)"
answer="$(grep -E '^(status|error) ' <<<"$out" | head -n 1)"
tcp="$(grep -Ex 'open|closed|refused' <<<"$out" | head -n 1)"
[[ "$answer" == "status 401" ]] &&
  pass "the same token copied to another pod in ruum-apps is refused (401)" ||
  fail "the copied token from another pod answered '${answer:-nothing}', want 'status 401' (the stand-in's output had $(wc -l <<<"$out" | tr -d ' ') lines)"
if [[ -n "$standin_ip" ]] && kubectl -n ruum logs -l app=ruum-runtime-api --since-time="$since" --tail=-1 --prefix=false 2>/dev/null |
  grep -F 'runtime_peer_refused' | grep -qF "$standin_ip"; then
  pass "the runtime API logged runtime_peer_refused for the stand-in's address $standin_ip"
else
  note "no runtime_peer_refused line of the runtime API names the stand-in's address '${standin_ip:-unknown}' (the 401 above decides)"
fi
if [[ "$listen" != open ]]; then
  fail "the sandbox $pod does not answer on its own port $pod_ip:8080 ('${listen:-no answer}'): the path between sandboxes is unproven"
elif [[ "$tcp" == closed || "$tcp" == refused ]]; then
  pass "another pod in ruum-apps cannot open the sandbox's port ($pod_ip:8080, $tcp; the sandbox itself answers there): no path between sandboxes"
else
  fail "another pod in ruum-apps got '${tcp:-no answer}' for the sandbox's port $pod_ip:8080, want closed or refused"
fi

# 5. An app that calls a bound API (DNS by hostAliases, the binding path).
if [[ -z "$CALLER" ]]; then
  blocked "the binding path: no caller app (RUUM_RTAPI_CALLER_HOST; status.sh takes STG_SMOKE_RTAPI_CALLER_HOST): the person deploys testapps/node22-api and node22-caller once (README \"The runtime API on staging\")"
  binding=blocked
  finish
fi
body="$(curl -s --max-time 60 "https://$CALLER/rtdeploy" || true)"
if ! jq -e . >/dev/null 2>&1 <<<"$body"; then
  fail "https://$CALLER/rtdeploy did not answer JSON (is testapps/node22-caller deployed there?)"
  finish
fi
[[ "$(jq -r '.self.status // .self.error' <<<"$body")" == 200 ]] && pass "the caller reaches ruum.internal by its hosts line (GET /v1/self 200)" ||
  fail "the caller's GET http://ruum.internal/v1/self: $(jq -c .self <<<"$body")"
jq -e '.bound.status == 200 and (.bound.body | fromjson? | .app == "ruum-rtdeploy-api" and .ruum_user == true)' >/dev/null 2>&1 <<<"$body" &&
  pass "the caller reaches the bound API through the internal gateway ($(jq -r .binding_address <<<"$body"): 200, with a Ruum-User)" ||
  fail "the caller's call of the bound API: $(jq -c '{binding_address, bound: {status: .bound.status, error: .bound.error}}' <<<"$body")"
[[ "$(jq -r '.unbound.error // empty' <<<"$body")" =~ ^(ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ETIMEDOUT)$ ]] &&
  pass "a name that no binding gives does not resolve in the sandbox ($(jq -r .unbound.error <<<"$body"))" ||
  fail "the caller's call of an unbound name: $(jq -c .unbound <<<"$body") (want a resolution error)"
cpod="$(kubectl -n $NS get pods -l ruum.env=live --field-selector=status.phase=Running -o json 2>/dev/null |
  jq -r --arg ip "$RT_IP" '[.items[] | select(.metadata.deletionTimestamp == null) | select(any(.spec.hostAliases[]?; .hostnames | index("hello.hello.ruum.internal")))][0].metadata.name // empty')"
if [[ -z "$cpod" ]]; then
  fail "no running sandbox pod has a hosts line for hello.hello.ruum.internal"
else
  aliases="$(kubectl -n $NS get pod "$cpod" -o json | jq -c '[.spec.hostAliases[]? | {ip, hostnames}]')"
  jq -e --arg ip "$RT_IP" '(map(select(.hostnames | index("ruum.internal"))) | length == 1 and .[0].ip == $ip) and (map(select(.hostnames | index("hello.hello.ruum.internal"))) | .[0].ip == $ip)' >/dev/null <<<"$aliases" &&
    pass "the caller's pod $cpod has hostAliases ruum.internal and hello.hello.ruum.internal at the runtime API's Service ($RT_IP)" ||
    fail "the caller's pod $cpod has hostAliases $aliases, want ruum.internal and hello.hello.ruum.internal at $RT_IP"
fi
finish
