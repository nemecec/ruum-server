#!/usr/bin/env bash
# The internet of apps and builds on the real cluster (card EGRESS-1; README "Internet for apps and
# builds"). In the tools container with the admin kubeconfig (status.sh --checks runs it through
# tool.sh; release.sh needs its success line):
#
#   deploy/staging/tool.sh env RUUM_EGRESS_HOST=<host of a public node22 app> \
#     [RUUM_EGRESS_APP_HOST=<host of testapps/node22-egress>] bash deploy/staging/ops/egress-check.sh
#
# 1. The settings: what the release says (`egressControl` of the ConfigMap ruum-release, from
#    egress.control of the chart) and what runs (the settings of ruum-server, the control port's
#    Service). `off` with neither running: the internet is off, the last line says so, and nothing
#    else is checked. A release from before card EGRESS-1 says nothing and counts as off. Any
#    difference is a FAIL: a broken deploy, or turned off by hand.
# 2. A new build (`ruum-server build-check` in a server pod): one build pod, as every build pod,
#    installs a real npm dependency through the proxy; the package registry opens, and an
#    undeclared host (403, `allow`), the metadata address and the pod's address without its
#    credential are refused, nothing opens around the proxy, and the build's scripts do not see the
#    credential. No image is pushed.
# 3. The sandbox's own way out: the check wakes the app at RUUM_EGRESS_HOST and takes its running
#    pod (found by the app's identity in the platform database, as ops/runtime-api-check.sh).
#    Inside that pod, with the credential of the app's own process: a tunnel to registry.npmjs.org
#    opens (200). Without the credential the same address is refused (407, `credential`): this is
#    what a new pod with the address of an ended one gets (backlog I6-17). The metadata address, a
#    ruum-server pod and a name of the cluster are refused (403, `address`), and port 22
#    (403, `port`).
# 4. Another app's registration: the credential, copied through a pipe (never printed or stored),
#    from a stand-in pod of the sandbox shape in ruum-apps is refused: 403 `unknown_source`, or 407
#    `credential` when the stand-in got the address of a pod whose registration still runs.
# 5. With RUUM_EGRESS_APP_HOST (testapps/node22-egress, deployed once by the person): the app was
#    built with an npm dependency and uses it, an ordinary fetch of its declared host works, and
#    an undeclared host is refused (403, `allow`). Without the setting: a loud SKIP, and the last
#    line says so. The app needs an npm dependency, so it can be built only after the first release
#    with the internet on. Once the setting is there, a failure here fails the release.
#
# An app without a place in its space (card OPS-12, ops/app-call.sh): the check waits until an idle app
# sleeps, or says BLOCKED with the reason and "INCOMPLETE", with no success line.
#
# Prints PASS/FAIL/BLOCKED/ERROR/NOTE lines, and "egress-check: all checks passed" when nothing failed (with
# "(app path SKIPPED)" without the app of step 5). Exit 1 on a FAIL, else 2 on an ERROR line
# (a cluster read that kept failing, ops/kube-read.sh) or without a place. Writes nothing but the stand-in pod
# (deleted at once) and the build pod, and sends one request to each app. No credential is printed.
set -uo pipefail
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
# shellcheck source=app-call.sh
. "$(dirname "${BASH_SOURCE[0]}")/app-call.sh"
trap kread_cleanup EXIT
NS=ruum-apps
DATA_NS=data
HOST="${RUUM_EGRESS_HOST:-}"
APP="${RUUM_EGRESS_APP_HOST:-}"
WAKE_WAIT="${RUUM_EGRESS_WAKE_WAIT:-240}"
[[ "$WAKE_WAIT" =~ ^[0-9]{1,4}$ ]] || { echo "egress-check: RUUM_EGRESS_WAKE_WAIT must be a number" >&2; exit 64; }
failed=0 readerr=0 skipped=0 busy=0
pass() { printf 'PASS egress: %s\n' "$*"; }
fail() { printf 'FAIL egress: %s\n' "$*"; failed=1; }
unread() { printf 'ERROR egress: %s (a cluster read, not a check result)\n' "$*"; readerr=1; }
# noplace WHAT: a test app got no place in its space in the whole wait (card OPS-12): nothing is proven, so
# there is no success line, and release.sh stops and names it.
noplace() { printf 'BLOCKED egress: %s: %s, also after %s s (no place for a test app, not a check result)\n' "$1" "$APP_BUSY_WHY" "$APP_BUSY_WAIT"; busy=1; }
finish() {
  if [[ $failed != 0 ]]; then echo "egress-check: FAILED"; exit 1
  elif [[ $busy != 0 ]]; then echo "egress-check: INCOMPLETE (a test app got no place in its space: run it again when other apps of the space sleep)"; exit 2
  elif [[ $readerr != 0 ]]; then echo "egress-check: INCOMPLETE (a cluster read failed, not a check result: run it again)"; exit 2
  elif [[ $skipped != 0 ]]; then echo "egress-check: all checks passed (app path SKIPPED)"
  else echo "egress-check: all checks passed"
  fi
  exit 0
}

# 1. The settings.
dep="$(kread --nonempty kubectl -n ruum get deployment ruum-server -o json)" ||
  { unread "could not read the Deployment ruum/ruum-server: $(kread_err)"; finish; }
envof() { jq -r --arg n "$1" '.spec.template.spec.containers[] | select(.name == "server") | (.env // [])[] | select(.name == $n) | .value // empty' <<<"$dep"; }
port_svc="$(kread kubectl -n ruum get service ruum-egress-control --ignore-not-found -o name)" ||
  { unread "could not read the Service ruum/ruum-egress-control: $(kread_err)"; finish; }
release="$(kread --nonempty kubectl -n ruum get configmap ruum-release -o json)" ||
  { unread "could not read the ConfigMap ruum/ruum-release: $(kread_err)"; finish; }
intended="$(jq -r '.data.egressControl // "off"' <<<"$release")"
has_env="$(envof RUUM_KUBE_EGRESS_CONTROL)" has_port="${port_svc//[[:space:]]/}"
if [[ "$intended" == off && -z "$has_env" && -z "$has_port" ]]; then
  echo "NOTE egress: this release has the internet off (egress.control false in charts/ruum, or a release from before card EGRESS-1)"
  echo "egress-check: the internet of apps and builds is off"
  exit 0
elif [[ "$intended" != on || -z "$has_env" || -z "$has_port" ]]; then
  fail "the release says the internet is '$intended', but the settings of ruum-server are $([[ -n "$has_env" ]] && echo there || echo missing) and the proxy's control port is $([[ -n "$has_port" ]] && echo there || echo missing) (turned off by hand, or a broken deploy)"
  finish
fi
pass "ruum-server registers apps and builds at $(envof RUUM_KUBE_EGRESS_CONTROL)"
proxy="$(kread --nonempty kubectl -n ruum get service ruum-egress -o jsonpath='{.spec.clusterIP}')" ||
  { unread "could not read the Service ruum/ruum-egress: $(kread_err)"; finish; }
server_ip="$(kread --nonempty kubectl -n ruum get pods -l app=ruum-server --field-selector=status.phase=Running -o jsonpath='{.items[0].status.podIP}')" ||
  { unread "could not read the address of a ruum-server pod: $(kread_err)"; finish; }

# 2. A new build. Its output is the server's own words: no app and no script writes into it.
out="$(knet kubectl -n ruum exec deploy/ruum-server -c server -- /app/ruum-server build-check)"
build_rc=$?
if [[ $build_rc == 0 && "$(grep -c '^PASS ' <<<"$out")" == 7 ]]; then
  sed -n 's/^PASS /PASS egress: /p' <<<"$out"
elif net_error "$out"; then
  unread "the check build lost the admin tunnel: $(tail -n 1 <<<"$out")"
else
  fail "the check build of ruum-server did not prove the internet of builds: $(grep -E '^Error|build-check' <<<"$out" | tail -n 1 | head -c 600)"
fi

# 3. The sandbox's own way out.
[[ -n "$HOST" ]] || { fail "no public node22 app to test with (RUUM_EGRESS_HOST; status.sh takes STG_SMOKE_NODE22_HOST): the internet is on but unproven"; finish; }
UUID_RE='[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
SLUG_RE='^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
domain="$(envof RUUM_APPS_DOMAIN)"
rest="${HOST%".$domain"}"
app="${rest%%.*}" tenant="${rest#*.}"
if [[ -z "$domain" || "$HOST" != *".$domain" || ! "$app" =~ $SLUG_RE || ! "$tenant" =~ $SLUG_RE ]]; then
  fail "RUUM_EGRESS_HOST '$HOST' is not <app>.<space>.$domain"; finish
fi
primary="$(kread --nonempty kubectl -n $DATA_NS get cluster pg -o jsonpath='{.status.currentPrimary}')" ||
  { unread "could not read the data cluster's primary: $(kread_err)"; finish; }
[[ "$primary" =~ ^pg-[0-9]+$ ]] || { fail "odd primary '$primary' of the platform database"; finish; }
ids="$(kread kubectl -n $DATA_NS exec "$primary" -c postgres -- psql -U postgres -d ruum -tAX -c \
  "select tenant_id || ' ' || app_id from ruum_app_host_lookup('$tenant', '$app')")" ||
  { unread "could not ask the platform database for the app at $HOST: $(kread_err)"; finish; }
[[ "$ids" =~ ^$UUID_RE\ $UUID_RE$ ]] || { fail "the platform database names no live app for $HOST"; finish; }
pod="" list="" waits=0
deadline=$(($(date +%s) + WAKE_WAIT))
while :; do
  app_call 20 "https://$HOST/healthz"
  if list="$(kread kubectl -n $NS get pods -l "ruum.managed=ruum-runtime,ruum.tenant=${ids% *},ruum.app=${ids#* },ruum.env=live" -o json)"; then
    seen=1
    pod="$(jq -r '[.items[] | select(.status.phase == "Running" and .metadata.deletionTimestamp == null)
      | select(any(.status.containerStatuses[]?; .name == "app" and .ready == true))] | if length == 1 then .[0].metadata.name else "" end' <<<"$list")"
  else seen=0; fi
  [[ -z "$pod" ]] || break
  # No place in the space: a longer wait, once (card OPS-12).
  if [[ $waits == 0 && "$(app_state "$APP_CODE" "$APP_BODY")" == busy ]]; then
    app_busy_note "https://$HOST/healthz"
    waits=1 deadline=$(($(date +%s) + APP_BUSY_WAIT))
  fi
  [[ $(date +%s) -lt $deadline ]] || break
  sleep 5
done
[[ -n "$pod" || $seen == 1 ]] || { unread "could not list the sandbox pods of the app at $HOST: $(kread_err)"; finish; }
if [[ -z "$pod" && "$(app_state "$APP_CODE" "$APP_BODY")" == busy ]]; then
  noplace "the sandbox checks: the app at $HOST did not start"; finish
fi
[[ -n "$pod" ]] || { fail "not exactly one running sandbox pod of the app at $HOST within $WAKE_WAIT s (with the internet on an app runs only once it is registered at the egress proxy)"; finish; }
image="$(kread --nonempty kubectl -n $NS get pod "$pod" -o jsonpath='{.spec.containers[?(@.name=="app")].image}')" ||
  { unread "could not read the image of the sandbox $pod: $(kread_err)"; finish; }

# The credential of the app: the driver gives it to the app's process with the launch data, not to
# the pod, so a `kubectl exec` has the address without it. Same user, so its environment reads.
JS_CRED='const fs=require("fs");let c="";for(const p of fs.readdirSync("/proc")){if(!/^[0-9]+$/.test(p))continue;try{const m=/(?:^|\0)HTTPS_PROXY=http:\/\/([a-z]+:[0-9a-f]{64})@/.exec(fs.readFileSync("/proc/"+p+"/environ","latin1"));if(m){c=m[1];break}}catch(e){}}'
# CONNECT through the proxy (argv 1:2) for each "<label>=<host>:<port>[=none]"; prints "<label>
# <status> <deny reason or ->" or "<label> error <code>". `none`: without the credential.
JS_CONNECT='(async()=>{const http=require("http");const[,h,p,...ts]=process.argv;if(!c)console.log("credential missing -");for(const t of ts){const[l,to,no]=t.split("=");if(!no&&!c)continue;console.log(await new Promise(ok=>{const r=http.request({host:h,port:Number(p),method:"CONNECT",path:to,agent:false,timeout:15000,headers:no?{}:{"proxy-authorization":"Basic "+Buffer.from(c).toString("base64")}});const d=(s,k)=>{(k||s.socket).destroy();ok(l+" "+s.statusCode+" "+(s.headers["x-ruum-egress-deny"]||"-"))};r.on("connect",d);r.on("response",s=>d(s));r.on("timeout",()=>r.destroy(Object.assign(new Error("t"),{code:"ETIMEDOUT"})));r.on("error",e=>ok(l+" error "+(e.code||"error")));r.end()}))}})()'
out="$(knet kubectl -n $NS exec "$pod" -c app -- node -e "$JS_CRED;$JS_CONNECT" "$proxy" 3128 \
  own=registry.npmjs.org:443 none=registry.npmjs.org:443=none metadata=169.254.169.254:443 server="$server_ip:443" \
  name=kubernetes.default.svc.cluster.local:443 port=registry.npmjs.org:22)"
# want OUTPUT LABEL ANSWER TEXT [ANSWER2]: the answer of one probe.
want() {
  local got
  got="$(awk -v l="$2" '{ sub(/\r$/, "") } $1 == l { print $2 " " $3; exit }' <<<"$1")"
  if [[ "$got" == "$3" || ( -n "${5:-}" && "$got" == "$5" ) ]]; then pass "$4 ($got)"
  elif [[ -z "$got" ]] && net_error "$1"; then unread "no answer for '$4': $(tail -n 1 <<<"$1")"
  else fail "$4: got '${got:-no answer}', want '$3'${5:+ or '$5'}"
  fi
}
[[ "$out" != *"credential missing"* ]] || fail "no process of the sandbox $pod has a proxy credential (HTTPS_PROXY of its launch data)"
want "$out" own "200 -" "an app reaches a public host with its own credential"
want "$out" none "407 credential" "the app's address alone opens nothing"
want "$out" metadata "403 address" "no way to the metadata address"
want "$out" server "403 address" "no way to a pod of the platform"
want "$out" name "403 address" "no way to a name of the cluster"
want "$out" port "403 port" "no other port than 443"

# 4. The copied credential from a stand-in of the sandbox shape (as ops/runtime-api-check.sh).
JS_STDIN='const c=require("fs").readFileSync(0,"utf8").trim()'
spec="$(jq -cn --arg img "$image" --arg js "$JS_STDIN;$JS_CONNECT" --arg proxy "$proxy" '{spec: {
  restartPolicy: "Never", runtimeClassName: "gvisor", serviceAccountName: "ruum-sandbox", automountServiceAccountToken: false,
  securityContext: { runAsNonRoot: true, runAsUser: 65534, runAsGroup: 65534, seccompProfile: { type: "RuntimeDefault" } },
  volumes: [{name: "ruum-bin", emptyDir: {medium: "Memory"}},
    {name: "ruum-id", projected: {sources: [{serviceAccountToken: {path: "token", audience: "ruum-supervisor", expirationSeconds: 600}}]}}],
  containers: [{ name: "standin", image: $img, stdin: true, stdinOnce: true,
    command: ["node", "-e", $js, $proxy, "3128", "copied=registry.npmjs.org:443"],
    resources: { requests: { cpu: "50m", memory: "64Mi" }, limits: { memory: "128Mi" } },
    securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } },
    volumeMounts: [{name: "ruum-bin", mountPath: "/ruum/bin", readOnly: true}, {name: "ruum-id", mountPath: "/ruum/id", readOnly: true}] }]
}} | .spec.initContainers = [.spec.containers[0] | .name = "ruum-supervisor" | .command = ["true"] | del(.stdin, .stdinOnce) | .volumeMounts = [{name: "ruum-bin", mountPath: "/ruum/bin"}]]')"
if ! pod_gone $NS egress-standin; then
  unread "could not remove a leftover stand-in pod $NS/egress-standin: $(kread_err)"
else
  out="$(kubectl -n $NS exec "$pod" -c app -- node -e "$JS_CRED;process.stdout.write(c)" 2>/dev/null |
    kubectl -n $NS run egress-standin --image="$image" --restart=Never --rm -i --quiet --overrides="$spec" 2>&1
    echo "pipe ${PIPESTATUS[0]} ${PIPESTATUS[1]}")"
  kread kubectl -n $NS delete pod egress-standin --ignore-not-found --wait=false >/dev/null || true
  if [[ "$out" == *"credential missing"* ]]; then
    fail "the stand-in got no credential from the sandbox $pod: the copied credential is unproven"
  else
    want "$out" copied "403 unknown_source" "another pod gets nothing with the app's credential" "407 credential"
  fi
fi

# 5. The app with a dependency and an allow list.
if [[ -z "$APP" ]]; then
echo "SKIP egress: NOT TESTED: the internet is on, but no app with a dependency and an allow list proves it (RUUM_EGRESS_APP_HOST; status.sh takes STG_SMOKE_EGRESS_HOST): deploy testapps/node22-egress once and set it (README \"Internet for apps and builds\")"
  skipped=1
  finish
fi
# egress_answer: the judge of app_ask: the page of the test app, whatever its results are.
egress_answer() { if jq -e '.app == "ruum-node22-egress"' <<<"$APP_BODY" >/dev/null 2>&1; then echo ok; else app_state "$APP_CODE" "$APP_BODY"; fi; }
app_rc=0
# shellcheck disable=SC2034 # app_ask reads it
APP_RETRY_WAIT="$WAKE_WAIT"
app_ask 90 "https://$APP/egress" egress_answer || app_rc=$?
page="$APP_BODY"
if [[ $app_rc == 3 ]]; then noplace "the app path: the test app at $APP did not start"; finish
elif [[ $app_rc != 0 ]]; then fail "the test app at $APP did not answer /egress within $WAKE_WAIT s (HTTP $APP_CODE)"; finish; fi
field() { jq -r "$1" <<<"$page" 2>/dev/null; }
app_want() { # app_want FILTER WANT TEXT
  local got
  got="$(field "$1")"
  [[ "$got" == "$2" ]] && pass "$3" || fail "$3: got '$got', want '$2'"
}
app_want '.dependency' true "an app with an npm dependency was built and uses it"
app_want '.fetch.status // .fetch.error' 200 "an ordinary fetch of a declared host works"
app_want '"\(.declared.status) \(.declared.deny)"' "200 null" "the declared host opens"
app_want '"\(.undeclared.status) \(.undeclared.deny)"' "403 allow" "an undeclared host is refused"
app_want '"\(.metadata.status) \(.metadata.deny)"' "403 allow" "an address is never a declared host"
finish
