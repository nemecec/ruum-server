#!/usr/bin/env bash
# Tests of ops/runtime-api-check.sh (card RT-DEPLOY), offline with a fake kubectl and curl:
# - the sandbox is found by the app's identity from the platform database, never the newest pod
#   of any tenant (review of RT-DEPLOY, 3), and two pods of the app fail;
# - a failed token copy, an empty token, or a 401 without the runtime API's runtime_peer_refused
#   line for the stand-in's address fails (Kimi review of RT-DEPLOY, 1); the token is never printed;
# - the binding check: a request with a Host the caller has no binding for must be refused
#   (review of RT-DEPLOY, 2); the caller's pod is found by its identity too;
# - the sandbox has exactly the published app-token keys, no private member (card APP-KEYS);
# - a live release without a runtime API image (from before RT-DEPLOY) says so (review 1).
# Needs jq.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/runtime-api-check.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
F="$TMP/state"; mkdir -p "$TMP/bin" "$F"
T=11111111-1111-7111-8111-111111111111
A=22222222-2222-7222-8222-222222222222
C=33333333-3333-7333-8333-333333333333
O=44444444-4444-7444-8444-444444444444
TOKEN=fake-workload-token-not-for-print
IMG=ghcr.io/nemecec/ruum-gateway@sha256:$(printf '%064d' 1)

pod() { # name tenant app [hostAliases json]
  printf '{"metadata":{"name":"%s","labels":{"ruum.managed":"ruum-runtime","ruum.tenant":"%s","ruum.app":"%s","ruum.env":"live"}},"spec":{"hostAliases":%s},"status":{"phase":"Running","containerStatuses":[{"name":"app","ready":true}]}}' \
    "$1" "$2" "$3" "${4:-[]}"
}
deploy_json() { # container env...
  local c="$1" env="" kv; shift
  for kv in "$@"; do env+="{\"name\":\"${kv%%=*}\",\"value\":\"${kv#*=}\"},"; done
  printf '{"spec":{"template":{"spec":{"containers":[{"name":"%s","env":[%s]}]}}}}' "$c" "${env%,}"
}
deploy_json server RUUM_PUBLIC_URL=https://staging.ruum.test/ RUUM_KUBE_INTERNAL_GATEWAY=ruum-runtime-api.ruum.svc.cluster.local:80 RUUM_APPS_DOMAIN=apps.ruum.test RUUM_KUBE_SUPERVISOR_IMAGE=sup@sha256:new >"$F/d-server"
deploy_json gateway RUUM_GATEWAY_ISSUER=https://staging.ruum.test >"$F/d-gateway"
# (A check line: tests/runtime-network.sh allows the setting's name with its marker, backlog T-284.)
deploy_json runtime-api RUUM_RUNTIME_ISSUER=https://staging.ruum.test "RUUM_RUNTIME_CALLER_NETWORK=core" >"$F/d-rt" # runtime-network: check

cat >"$TMP/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"
printf '%s\n' "$*" >>"$F/calls"
a="$*"
# noise: what Node and kubectl write on standard error after the answer (release run 46, card OPS-12).
noise() {
  [[ ! -f "$F/noise" ]] || { printf '%s\r\n' "(node:30) [UNDICI-EHPA] Warning: EnvHttpProxyAgent is experimental, expect them to change at any time." "(Use \`node --trace-warnings ...\` to show where the warning was created)" >&2; }
}
case "$a" in
  "-n ruum get service ruum-runtime-api --ignore-not-found -o name") echo service/ruum-runtime-api ;;
  "-n ruum get deployment ruum-runtime-api -o name") [[ -f "$F/no-rt-deploy" ]] && exit 1; echo deployment.apps/ruum-runtime-api ;;
  "-n ruum get configmap ruum-release -o jsonpath={.data.runtimeApi}") cat "$F/release-rtapi" ;;
  "-n ruum get deployment ruum-server -o json") cat "$F/d-server" ;;
  "-n ruum get deployment ruum-gateway -o json") cat "$F/d-gateway" ;;
  "-n ruum get deployment ruum-runtime-api -o json") cat "$F/d-rt" ;;
  "-n ruum get pods -l app=ruum-runtime-api --field-selector=status.phase=Running -o name") printf 'pod/ruum-runtime-api-a\npod/ruum-runtime-api-b\n' ;;
  "-n ruum get service ruum-runtime-api -o jsonpath={.spec.clusterIP}") echo 10.96.0.50 ;;
  "-n data get cluster pg -o jsonpath={.status.currentPrimary}") echo pg-1 ;;
  "-n data exec pg-1 -c postgres -- psql "*)
    [[ "$a" == *"from ruum_app_host_lookup('team', 'node22')"* ]] && echo "$FAKE_T $FAKE_A"
    [[ "$a" == *"from ruum_app_host_lookup('team', 'rtdeploy-caller')"* ]] && echo "$FAKE_T $FAKE_C"
    exit 0 ;;
  "-n ruum-apps get pods -l ruum.managed=ruum-runtime,ruum.tenant=$FAKE_T,ruum.app=$FAKE_C,"*) printf '{"items":[%s]}' "$(cat "$F/caller-pod")" ;;
  "-n ruum-apps get pods -l ruum.managed=ruum-runtime,ruum.tenant="*) cat "$F/pods" ;;
  "-n ruum-apps get pod "*" -o jsonpath={.status.podIP}")
    [[ -f "$F/ip-fail" ]] && { echo "Unable to connect to the server: net/http: TLS handshake timeout" >&2; exit 1; }
    echo 10.1.0.5 ;;
  "-n ruum-apps get pod "*" -o jsonpath={.status.startTime}") echo "${FAKE_START:-2026-12-16T10:00:00Z}" ;;
  "-n ruum-apps get pod "*"initContainers"*) cat "$F/pod-sup" ;;
  "-n ruum-apps get pod "*" -o jsonpath="*image*)
    [[ -f "$F/img-fail" ]] && { echo "Unable to connect to the server: net/http: TLS handshake timeout" >&2; exit 1; }
    # img-empty: how many of the next image reads answer nothing (card OPS-8, review).
    if [[ -s "$F/img-empty" ]] && (( $(cat "$F/img-empty") > 0 )); then echo $(($(cat "$F/img-empty") - 1)) >"$F/img-empty"; exit 0; fi
    echo "$FAKE_IMG" ;;
  "-n ruum-apps get pod "*" -o json") cat "$F/caller-pod" ;;
  "-n ruum-apps exec "*" -c app -- "*visitor-env*) cat "$F/visitor-env"; noise ;;
  "-n ruum-apps exec "*" -c app -- "*'require("net")'*) echo open; noise ;;
  "-n ruum-apps exec "*" -c app -- sh -c "*app-jwks.json*)
    # keys-error: the file is there, but cat cannot read it.
    [[ ! -f "$F/keys-error" ]] || { echo "cat: can't open '/var/run/ruum/app-jwks.json': Permission denied" >&2; echo "command terminated with exit code 1" >&2; exit 1; }
    # The check's own command runs here, on the fake's file.
    script="${a##*-- sh -c }"
    sh -c "${script//\/var\/run\/ruum\/app-jwks.json/$F/keys-sandbox}"; rc=$?
    # keys-next: the file of the sandbox after its next poll.
    [[ ! -f "$F/keys-next" ]] || mv "$F/keys-next" "$F/keys-sandbox"
    noise
    [[ $rc == 0 ]] || echo "command terminated with exit code $rc" >&2
    exit "$rc" ;;
  "-n ruum-apps exec "*" -c app -- sh -c "*)
    # self-net: how many of the next own requests lose the tunnel (card OPS-8).
    if [[ -s "$F/self-net" ]] && (( $(cat "$F/self-net") > 0 )); then
      echo $(($(cat "$F/self-net") - 1)) >"$F/self-net"; echo "error: unexpected EOF" >&2; exit 1
    fi
    if [[ -f "$F/self-401" ]]; then echo "status 401"; else echo "status 200"; fi; noise ;;
  "-n ruum get configmap ruum-runtime-api-jwks -o jsonpath={.data.user\\.json}") cat "$F/keys-published" ;;
  "-n ruum-apps exec "*" -c app -- cat /var/run/ruum/token")
    echo "$a" >>"$F/token-read"
    [[ -f "$F/token-fail" ]] && exit 1
    [[ -f "$F/token-empty" ]] || printf '%s' "$FAKE_TOKEN" ;;
  "-n ruum-apps delete pod rtapi-standin "*) [[ "$a" == *--wait=true* && -f "$F/standin-stuck" ]] && { echo "Unable to connect to the server: net/http: TLS handshake timeout" >&2; exit 1; }; exit 0 ;;
  "-n ruum-apps get pod rtapi-standin --ignore-not-found -o name") [[ -f "$F/standin-stuck" ]] && echo pod/rtapi-standin; exit 0 ;;
  "-n ruum-apps run rtapi-standin "*)
    t="$(cat)"
    echo "addr 10.1.0.77"
    # standin-net: the attach loses the admin tunnel; standin-net-200 after a 200 answer.
    if [[ -f "$F/standin-net" || -f "$F/standin-net-200" ]]; then
      [[ -f "$F/standin-net-200" ]] && echo "status 200"
      echo "error: Unable to connect to the server: http2: client connection lost"; exit 1
    fi
    if [[ -z "$t" ]]; then echo "error notoken"; else echo "status 401"; fi
    echo closed
    exit "$(cat "$F/standin-rc" 2>/dev/null || echo 0)" ;;
  "-n ruum logs -l app=ruum-runtime-api "*)
    [[ -f "$F/rt-log-fail" ]] && { echo "Unable to connect to the server: net/http: TLS handshake timeout" >&2; exit 1; }
    cat "$F/rt-log" 2>/dev/null ;;
  *) echo "fake kubectl: unexpected $a" >&2; exit 1 ;;
esac
FAKE
cat >"$TMP/bin/curl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"
printf 'curl %s\n' "$*" >>"$F/calls"
# The answer N of a host: the file <name>.N (its first line is the status, and maybe the exit status of a curl
# whose transfer broke: "200 28"), else the good one. A file
# <name>.N- counts from N on.
answer() {
  local n i code cut
  n=$(($(cat "$F/n-$1" 2>/dev/null || echo 0) + 1)); echo "$n" >"$F/n-$1"
  if [[ -f "$F/$1.$n" ]]; then i="$F/$1.$n"; else i="$(ls "$F/$1".*- 2>/dev/null | head -n 1)"; [[ -n "$i" && "$n" -ge "$(sed 's/.*\.//; s/-$//' <<<"$i")" ]] || i=""; fi
  if [[ -n "$i" ]]; then read -r code cut <"$i"; printf '%s\n%s' "$(sed 1d "$i")" "$code"; exit "${cut:-0}"; else printf '%s\n200' "$2"; fi
}
for a in "$@"; do
  case "$a" in
    */rtdeploy) answer caller "$(cat "$F/rtdeploy")" ;;
    */healthz) answer healthz ok ;;
  esac
done
exit 0
FAKE
printf '#!/usr/bin/env bash\nexit 0\n' >"$TMP/bin/sleep"
chmod +x "$TMP/bin/kubectl" "$TMP/bin/curl" "$TMP/bin/sleep"

GOOD_BODY='{"self":{"status":200},"binding_address":"http://hello.hello.ruum.internal","bound":{"status":200,"body":"{\"app\":\"ruum-rtdeploy-api\",\"ruum_user\":true}"},"unbound":{"error":"ENOTFOUND"},"forged_binding":{"status":403},"forged_api":{"status":403}}'
ALIASES='[{"ip":"10.96.0.50","hostnames":["ruum.internal"]},{"ip":"10.96.0.50","hostnames":["hello.hello.ruum.internal"]}]'
jwks() { # kid...: a public key set (each x from its kid, 43 characters)
  jq -nc '{keys: [$ARGS.positional[] | {alg: "EdDSA", crv: "Ed25519", kid: ("kid-" + .), kty: "OKP", use: "sig", x: (("x-" + . + "A" * 43)[:43])}]}' --args "$@"
}
reset() {
  rm -rf "$F/calls" "$F/token-read" "$F/token-fail" "$F/token-empty" "$F/standin-rc" "$F/no-rt-deploy" "$F/self-401" \
    "$F/standin-stuck" "$F/rt-log-fail" "$F/self-net" "$F/ip-fail" "$F/img-fail" "$F/img-empty" "$F/standin-net" "$F/standin-net-200" "$F/noise" "$F"/n-* "$F"/caller.* "$F"/healthz.*
  echo "$IMG" >"$F/release-rtapi"
  echo 'visitor-env ' >"$F/visitor-env"
  rm -f "$F/keys-next" "$F/keys-error"; echo sup@sha256:new >"$F/pod-sup"
  jwks new old >"$F/keys-published"; jwks old new >"$F/keys-sandbox"
  # The smoke app's pod and a newer pod of another tenant (listed last, as the newest).
  printf '{"items":[%s,%s]}' "$(pod ruum-i-smoke-1 "$T" "$A")" "$(pod ruum-i-other-1 "$O" "$O")" >"$F/pods"
  echo "2026-12-16T10:00:01Z WARN ruum::security: a runtime API token came from an address that is not its sandbox event=\"runtime_peer_refused\" reason=\"peer\" peer=10.1.0.77" >"$F/rt-log"
  printf '%s' "$GOOD_BODY" >"$F/rtdeploy"
  pod ruum-i-caller-1 "$T" "$C" "$ALIASES" >"$F/caller-pod"
}
run() { # [caller host]
  rc=0
  out="$(PATH="$TMP/bin:$PATH" FAKE_STATE="$F" FAKE_T="$T" FAKE_A="$A" FAKE_C="$C" FAKE_TOKEN="$TOKEN" FAKE_IMG="$IMG" \
    RUUM_RTAPI_HOST=node22.team.apps.ruum.test RUUM_RTAPI_CALLER_HOST="${1:-}" RUUM_RTAPI_WAKE_WAIT=5 RUUM_RTAPI_KEYS_WAIT="${KEYS_WAIT:-0}" RUUM_APP_BUSY_WAIT="${BUSY_WAIT:-60}" RUUM_APP_RETRY_WAIT="${RETRY_WAIT:-60}" RUUM_STAGING_SMOKE_NODE22_READY=1 KUBE_READ_PAUSE=0 bash "$CHECK" 2>&1)" || rc=$?
  [[ "$out" != *"$TOKEN"* ]] || bad "rtapi-check: the token is in the output"
}

# node22 apps off on staging (decision 0008-5): the sandbox part is BLOCKED, not failed, and it
# reads no token and lists no app pod.
reset; rc=0
out="$(PATH="$TMP/bin:$PATH" FAKE_STATE="$F" FAKE_T="$T" FAKE_A="$A" FAKE_C="$C" FAKE_TOKEN="$TOKEN" FAKE_IMG="$IMG" \
  RUUM_RTAPI_HOST=node22.team.apps.ruum.test RUUM_RTAPI_WAKE_WAIT=5 RUUM_STAGING_SMOKE_NODE22_READY='' bash "$CHECK" 2>&1)" || rc=$?
[[ $rc == 0 && "$out" == *"BLOCKED sandbox checks: node22 apps are off on staging"* && "$out" == *"runtime-api-check: all checks passed (binding path BLOCKED)"* ]] &&
  ! grep -q "ruum.managed=ruum-runtime" "$F/calls" && [[ ! -s "$F/token-read" ]] &&
  ok "rtapi-check: with node22 apps off the sandbox part is BLOCKED and touches no app pod" || bad "rtapi-check node22 off: $rc $out"

reset; run
[[ $rc == 0 && "$out" == *"runtime-api-check: all checks passed (binding path BLOCKED)"* ]] && ok "rtapi-check: the good case passes (binding path BLOCKED without a caller)" || bad "rtapi-check good: $rc $out"
grep -qF "exec ruum-i-smoke-1 -c app -- cat /var/run/ruum/token" "$F/token-read" && ! grep -q ruum-i-other "$F/calls" &&
  ok "rtapi-check: the token comes from the smoke app's pod, never from another tenant's newer pod" || bad "rtapi-check: pod choice: $(cat "$F/calls")"
grep -qF -- "-l ruum.managed=ruum-runtime,ruum.tenant=$T,ruum.app=$A,ruum.env=live" "$F/calls" && ok "rtapi-check: the pods are listed by the app's tenant and app labels" || bad "rtapi-check: selector: $(grep get\ pods "$F/calls")"

reset; printf '{"items":[%s]}' "$(pod ruum-i-other-1 "$O" "$O")" >"$F/pods"; run
[[ $rc == 1 && "$out" == *"no running sandbox pod of the app at node22.team.apps.ruum.test"* && ! -f "$F/token-read" ]] &&
  ok "rtapi-check: only another tenant's pod running: FAIL, and no token is read" || bad "rtapi-check other only: $rc $out"
reset; printf '{"items":[%s,%s]}' "$(pod ruum-i-smoke-1 "$T" "$A")" "$(pod ruum-i-smoke-2 "$T" "$A")" >"$F/pods"; run
[[ $rc == 1 && "$out" == *"more than one running sandbox pod"* ]] && ok "rtapi-check: two pods of the app: FAIL" || bad "rtapi-check two pods: $rc $out"
reset; rc=0
out="$(PATH="$TMP/bin:$PATH" FAKE_STATE="$F" FAKE_T="$T" FAKE_A="$A" FAKE_C="$C" FAKE_TOKEN="$TOKEN" FAKE_IMG="$IMG" RUUM_RTAPI_HOST=unknown.team.apps.ruum.test RUUM_RTAPI_WAKE_WAIT=5 RUUM_STAGING_SMOKE_NODE22_READY=1 bash "$CHECK" 2>&1)" || rc=$?
[[ $rc == 1 && "$out" == *"the platform database names no live app for unknown.team.apps.ruum.test"* ]] && ok "rtapi-check: a host the database does not know: FAIL" || bad "rtapi-check unknown host: $rc $out"
reset; rc=0
out="$(PATH="$TMP/bin:$PATH" FAKE_STATE="$F" FAKE_T="$T" FAKE_A="$A" FAKE_C="$C" FAKE_TOKEN="$TOKEN" FAKE_IMG="$IMG" RUUM_RTAPI_HOST="x';drop.team.apps.ruum.test" RUUM_RTAPI_WAKE_WAIT=5 RUUM_STAGING_SMOKE_NODE22_READY=1 bash "$CHECK" 2>&1)" || rc=$?
[[ $rc == 1 ]] && ! grep -q "psql" "$F/calls" && ok "rtapi-check: a host that is not two slugs never reaches SQL" || bad "rtapi-check odd host: $rc $(cat "$F/calls")"

# A long log after the match (Kimi re-check 2): the line still counts under pipefail.
reset; { cat "$F/rt-log"; for _ in $(seq 1 20000); do echo "2026-12-16T10:00:02Z WARN ruum::security: event=\"runtime_peer_refused\" reason=\"peer\" peer=10.2.0.9 (another refused request, after the match)"; done; } >"$F/rt-log.big"; mv "$F/rt-log.big" "$F/rt-log"; run
[[ $rc == 0 && "$out" == *"logged runtime_peer_refused for the stand-in's address 10.1.0.77"* ]] && ok "rtapi-check: the peer-refused line is found in a long log (no broken pipe under pipefail)" || bad "rtapi-check long log: $rc $out"
reset; touch "$F/token-fail"; run
[[ $rc == 1 && "$out" == *"the token copy to the stand-in failed"* ]] && ok "rtapi-check: a failed token read fails (never the 401 of an empty token)" || bad "rtapi-check token fail: $rc $out"
reset; touch "$F/token-empty"; run
[[ $rc == 1 && "$out" == *"the stand-in got an empty token"* ]] && ok "rtapi-check: an empty token fails" || bad "rtapi-check empty token: $rc $out"
reset; echo 1 >"$F/standin-rc"; run
[[ $rc == 1 && "$out" == *"the token copy to the stand-in failed"* ]] && ok "rtapi-check: a stand-in that failed fails" || bad "rtapi-check stand-in rc: $rc $out"
reset; : >"$F/rt-log"; run
[[ $rc == 1 && "$out" == *"no runtime_peer_refused line"* ]] && ok "rtapi-check: a 401 without the peer-refused log line fails" || bad "rtapi-check no log: $rc $out"
reset; sed -i.bak 's/peer=10.1.0.77/peer=10.1.0.771/' "$F/rt-log"; run
[[ $rc == 1 && "$out" == *"no runtime_peer_refused line"* ]] && ok "rtapi-check: a log line of another address does not count" || bad "rtapi-check other address: $rc $out"

# Card APP-KEYS: the sandbox's app-token keys are the published ones, in any order.
reset; run
[[ $rc == 0 && "$out" == *"PASS the sandbox ruum-i-smoke-1 has the published app-token keys (kid-new,kid-old)"* ]] && ok "rtapi-check: the sandbox has the published app-token keys" || bad "rtapi-check keys: $rc $out"
reset; jwks old >"$F/keys-sandbox"; run
[[ $rc == 1 && "$out" == *"has the app-token keys kid-old, want the published kid-new,kid-old"* && "$out" != *"x-old"* ]] && ok "rtapi-check: a sandbox without the newest key fails, and no key is printed" || bad "rtapi-check stale keys: $rc $out"
reset; jwks old >"$F/keys-sandbox"; jwks new old >"$F/keys-next"; KEYS_WAIT=60 run
[[ $rc == 0 && "$out" == *"has the published app-token keys"* ]] && ok "rtapi-check: a rotation that reaches the sandbox in time passes" || bad "rtapi-check late keys: $rc $out"
reset; jwks new old | sed 's/x-old/x-odd/' >"$F/keys-sandbox"; run
[[ $rc == 1 ]] && ok "rtapi-check: another key under a published kid fails" || bad "rtapi-check foreign key: $rc $out"
reset; jwks new old | jq -c '.keys[1].d = "fake-private-part"' >"$F/keys-sandbox"; run
[[ $rc == 1 && "$out" == *"has a private member"* && "$out" != *"fake-private-part"* ]] && ok "rtapi-check: a private member in the sandbox's key file fails and is not printed" || bad "rtapi-check private: $rc $out"
reset; jwks new old | jq -c '.keys[1].d = "fake-private-part"' >"$F/keys-published"; run
[[ $rc == 1 && "$out" == *"the published user-token keys"*"have a private member"* && "$out" != *"fake-private-part"* ]] && ok "rtapi-check: a private member in the published keys fails and is not printed" || bad "rtapi-check published private: $rc $out"
reset; rm "$F/keys-sandbox"; run
[[ $rc == 1 && "$out" == *"has no app-token key file"* ]] && ok "rtapi-check: a sandbox of this release without the key file fails" || bad "rtapi-check no keys: $rc $out"
reset; rm "$F/keys-sandbox"; echo sup@sha256:old >"$F/pod-sup"; run
[[ $rc == 0 && "$out" == *"BLOCKED the app-token keys: an earlier release started the sandbox"* ]] && ok "rtapi-check: a sandbox of an earlier release without the key file is BLOCKED, not failed" || bad "rtapi-check old sandbox: $rc $out"
reset; jq -c '.keys[] |= del(.alg, .use)' "$F/keys-published" >"$F/keys-next"; mv "$F/keys-next" "$F/keys-sandbox"; run
[[ $rc == 0 && "$out" == *"has the published app-token keys"* ]] && ok "rtapi-check: a key without alg and use counts, as for the SDK" || bad "rtapi-check no alg: $rc $out"
# Only an absent file of an earlier release is BLOCKED (independent review of APP-KEYS): bad data,
# published or in the sandbox, fails with every supervisor.
for sup in new old; do
  # The last three: a short x, a kid of other characters, and the text of a file that is not there.
  for bad_set in '{"keys":[]}' 'not json' '{"keys":[{"kty":"RSA","kid":"kid-new","n":"x"}]}' \
    '{"keys":[{"kty":"OKP","crv":"Ed25519","kid":"bad","x":"x"}]}' "$(jwks new | sed 's/kid-new/kid new/')" 'command terminated with exit code 44'; do
    reset; echo "sup@sha256:$sup" >"$F/pod-sup"; echo "$bad_set" >"$F/keys-published"; rm "$F/keys-sandbox"; run
    [[ $rc == 1 && "$out" == *"FAIL the published user-token keys"*"are not a set of Ed25519 public keys"* ]] &&
      ok "rtapi-check: the published set '$bad_set' fails ($sup supervisor)" || bad "rtapi-check bad published set '$bad_set' ($sup supervisor): $rc $out"
    reset; echo "sup@sha256:$sup" >"$F/pod-sup"; echo "$bad_set" >"$F/keys-sandbox"; run
    [[ $rc == 1 && "$out" == *"FAIL the app-token key file of the sandbox"*"is not a set of Ed25519 public keys"* ]] &&
      ok "rtapi-check: the sandbox's key file '$bad_set' fails ($sup supervisor)" || bad "rtapi-check bad sandbox file '$bad_set' ($sup supervisor): $rc $out"
  done
  # A set with a key that the SDK skips, the same at both places, is not "the published keys".
  for change in '.x = "x"' '.alg = null' '.alg = false' '.alg = "RS256"' '.use = null' '.use = false' '.use = "enc"' '.ruum_dev = true'; do
    reset; echo "sup@sha256:$sup" >"$F/pod-sup"; jwks new old | jq -c ".keys[1] |= ($change)" | tee "$F/keys-published" >"$F/keys-sandbox"; run
    [[ $rc == 1 && "$out" == *"FAIL the published user-token keys"* ]] && ok "rtapi-check: a key with $change at both places fails ($sup supervisor)" || bad "rtapi-check key with $change ($sup supervisor): $rc $out"
  done
  reset; echo "sup@sha256:$sup" >"$F/pod-sup"; : >"$F/keys-sandbox"; run
  [[ $rc == 1 && "$out" == *"FAIL the app-token key file of the sandbox"* ]] && ok "rtapi-check: an empty key file fails ($sup supervisor)" || bad "rtapi-check empty file ($sup supervisor): $rc $out"
  reset; echo "sup@sha256:$sup" >"$F/pod-sup"; touch "$F/keys-error"; run
  [[ $rc == 1 && "$out" == *"FAIL the app-token key file of the sandbox"*"cannot be read"* ]] && ok "rtapi-check: a key file that cannot be read fails ($sup supervisor)" || bad "rtapi-check unreadable file ($sup supervisor): $rc $out"
done

# Card APP-ENV: the app's process has the settings of the visitor check; names only, never a value.
reset; run
[[ $rc == 0 && "$out" == *"PASS the app in the sandbox ruum-i-smoke-1 has RUUM_ISSUER, RUUM_AUDIENCE and RUUM_ENV of this app's live run"* ]] && grep -qE -- "visitor-env .* https://staging\.ruum\.test app:$A\$" "$F/calls" &&
  ok "rtapi-check: the app has the settings of the visitor check, compared with the core's issuer and the app of the host" || bad "rtapi-check visitor env: $rc $out"
reset; echo 'visitor-env RUUM_AUDIENCE' >"$F/visitor-env"; run
[[ $rc == 1 && "$out" == *"FAIL the app in the sandbox ruum-i-smoke-1 has no RUUM_AUDIENCE:"* ]] && ok "rtapi-check: an app without RUUM_AUDIENCE fails" || bad "rtapi-check no audience: $rc $out"
reset; echo 'visitor-env RUUM_ISSUER,RUUM_AUDIENCE,RUUM_ENV' >"$F/visitor-env"; echo sup@sha256:old >"$F/pod-sup"; run
[[ $rc == 0 && "$out" == *"BLOCKED the settings of the visitor check are not proven: another release started the sandbox"*"run this check again"* ]] && ok "rtapi-check: a sandbox of an earlier release without the settings is BLOCKED, not failed" || bad "rtapi-check old sandbox env: $rc $out"
for sup in new old; do
  for wrong in 'wrong:RUUM_AUDIENCE' 'RUUM_ISSUER,wrong:RUUM_ENV'; do
    reset; echo "sup@sha256:$sup" >"$F/pod-sup"; echo "visitor-env $wrong" >"$F/visitor-env"; run
    [[ $rc == 1 && "$out" == *"FAIL the app in the sandbox ruum-i-smoke-1 has not the settings of the visitor check of its live run ($wrong;"* ]] && ok "rtapi-check: a wrong value of a setting fails: $wrong ($sup supervisor)" || bad "rtapi-check wrong value $wrong ($sup supervisor): $rc $out"
  done
  reset; echo "sup@sha256:$sup" >"$F/pod-sup"; echo 'unread visitor-env' >"$F/visitor-env"; run
  [[ $rc == 1 && "$out" == *"FAIL the settings of the visitor check could not be read"* ]] && ok "rtapi-check: an app whose settings cannot be read fails ($sup supervisor)" || bad "rtapi-check odd env answer ($sup supervisor): $rc $out"
done
reset; echo 'error: unexpected EOF' >"$F/visitor-env"; run
[[ $rc == 2 && "$out" == *"ERROR could not look for the settings of the visitor check"* ]] && ok "rtapi-check: a lost tunnel at the settings is an ERROR line" || bad "rtapi-check env net: $rc $out"
# The script itself, on a /proc of files: PID 1 the supervisor, 7 the app, 12 its child, 40 an orphan
# that PID 1 took over, 100 the kubectl exec (its parent is outside: 0).
if command -v node >/dev/null; then
  js="$(sed -n "/^JS_ENV='/,/'\$/p" "$CHECK")"; js="${js#JS_ENV=\'}"; js="${js%\'}"
  [[ "$js" == *'proc="/proc/"'* ]] || bad "rtapi-check env script: no /proc to replace"
  js="${js/'proc="/proc/"'/proc=\"$TMP/proc/\"}"
  proc_of() { # PID PARENT [NAME=VALUE...]
    mkdir -p "$TMP/proc/$1"; printf 'Name:\tx\nPid:\t%s\nPPid:\t%s\nTracerPid:\t1\n' "$1" "$2" >"$TMP/proc/$1/status"
    printf 'PATH=/bin\0' >"$TMP/proc/$1/environ"; [[ $# == 2 ]] || printf '%s\0' "${@:3}" >>"$TMP/proc/$1/environ"
  }
  right=(RUUM_ISSUER=https://i.test RUUM_AUDIENCE=app:mine RUUM_ENV=live)
  wrong=(RUUM_ISSUER=https://not-for-print.test RUUM_AUDIENCE=app:not-for-print RUUM_ENV=preview)
  # env_case WANT TEXT: the answer of the script. Before it: the processes of the case.
  env_case() {
    local got; got="$(node -e "$js" https://i.test app:mine 2>&1)"
    [[ "$got" == "$1" ]] && ok "rtapi-check: the script answers '$got': $2" || bad "rtapi-check env script, $2: '$got', want '$1'"
  }
  others() { rm -rf "$TMP/proc"; mkdir -p "$TMP/proc/self"; proc_of 1 0; proc_of 12 7 "$@"; proc_of 40 1 "$@"; proc_of 100 0 "$@"; }
  others; proc_of 7 1 "${right[@]}"; env_case 'visitor-env ' "the app has the right values"
  others "${wrong[@]}"; proc_of 7 1 "${right[@]}"; env_case 'visitor-env ' "wrong values of other processes do not count"
  others "${right[@]}"; proc_of 7 1 "${wrong[@]}"; env_case 'visitor-env wrong:RUUM_ISSUER,wrong:RUUM_AUDIENCE,wrong:RUUM_ENV' "right values of other processes do not hide the app's"
  others "${right[0]}"; proc_of 7 1 "${wrong[@]}"; env_case 'visitor-env wrong:RUUM_ISSUER,wrong:RUUM_AUDIENCE,wrong:RUUM_ENV' "a process with fewer names does not hide the app's wrong ones"
  others "${right[@]}"; proc_of 7 1; env_case 'visitor-env RUUM_ISSUER,RUUM_AUDIENCE,RUUM_ENV' "right values of other processes do not stand in for the app's"
  others; proc_of 7 1 RUUM_ISSUER=https://i.test RUUM_AUDIENCE= RUUM_ENV=live; env_case 'visitor-env RUUM_AUDIENCE' "an empty value is none"
  others "${right[@]}"; rm -r "$TMP/proc/40"; env_case 'unread visitor-env' "no process of the supervisor"
  others; proc_of 7 1; rm "$TMP/proc/7/environ"; env_case 'unread visitor-env' "the app's environment cannot be read"
fi

reset; run rtdeploy-caller.team.apps.ruum.test
[[ $rc == 0 && "$out" == *"runtime-api-check: all checks passed"* && "$out" != *"BLOCKED)"* && "$out" == *"forged_api: 403"* ]] &&
  ok "rtapi-check: the binding path passes with the binding check refusing both forged Hosts" || bad "rtapi-check caller: $rc $out"
grep -qF -- "-l ruum.managed=ruum-runtime,ruum.tenant=$T,ruum.app=$C,ruum.env=live" "$F/calls" && ok "rtapi-check: the caller's pod is found by its identity" || bad "rtapi-check caller selector: $(cat "$F/calls")"
reset; jq -c '.forged_binding.status = 200' <<<"$GOOD_BODY" >"$F/rtdeploy"; run rtdeploy-caller.team.apps.ruum.test
[[ $rc == 1 && "$out" == *"with a Host it has no binding for (forged_binding)"* ]] && ok "rtapi-check: a forged Host that gets 200 fails" || bad "rtapi-check forged 200: $rc $out"
reset; jq -c '.forged_api.status = 401' <<<"$GOOD_BODY" >"$F/rtdeploy"; run rtdeploy-caller.team.apps.ruum.test
[[ $rc == 1 && "$out" == *"(forged_api)"* ]] && ok "rtapi-check: a forged Host refused by the token check (401), not the binding check, fails" || bad "rtapi-check forged 401: $rc $out"

# Card OPS-12, item 2: the answer counts by its form, not by its place among the lines.
reset; touch "$F/noise"; run rtdeploy-caller.team.apps.ruum.test
[[ $rc == 0 && "$out" == *"runtime-api-check: all checks passed"* && "$out" == *"has RUUM_ISSUER, RUUM_AUDIENCE and RUUM_ENV"* && "$out" == *"has the published app-token keys"* ]] &&
  ok "rtapi-check: a warning of Node after the answers changes nothing" || bad "rtapi-check noise: $rc $out"
reset; touch "$F/noise"; echo 'visitor-env RUUM_AUDIENCE' >"$F/visitor-env"; run
[[ $rc == 1 && "$out" == *"has no RUUM_AUDIENCE:"* ]] && ok "rtapi-check: a missing setting is found before a warning of Node too" || bad "rtapi-check noise, no audience: $rc $out"
reset; touch "$F/noise"; : >"$F/visitor-env"; run
[[ $rc == 1 && "$out" == *"FAIL the settings of the visitor check could not be read"* ]] && ok "rtapi-check: a warning without an answer is no answer" || bad "rtapi-check noise only: $rc $out"
reset; printf 'visitor-env \nvisitor-env RUUM_ENV\n' >"$F/visitor-env"; run
[[ $rc == 1 && "$out" != *"PASS the app in the sandbox"* ]] && ok "rtapi-check: two different answers never pass" || bad "rtapi-check two answers: $rc $out"
# The other order (review of OPS-12, 1): the last of two answers is a good one.
reset; printf 'visitor-env RUUM_ENV\nvisitor-env \n' >"$F/visitor-env"; run
[[ $rc == 1 && "$out" == *"FAIL the settings of the visitor check could not be read"* && "$out" != *"PASS the app in the sandbox"* ]] && ok "rtapi-check: two different answers never pass, also when the last one is good" || bad "rtapi-check two answers, good one last: $rc $out"
reset; touch "$F/noise"; echo 'connection refused' >"$F/keys-sandbox"; run
[[ $rc == 1 && "$out" == *"FAIL the app-token key file of the sandbox"* ]] && ok "rtapi-check: a key file with the text of a network error is a bad file, not a lost tunnel" || bad "rtapi-check key file net text: $rc $out"

# Card OPS-12, items 3 and 4: no place in the space, and a first call that fails.
CALLER_HOST=rtdeploy-caller.team.apps.ruum.test
bound503() { jq -c --arg m "$1" '.bound = {status: 503, body: ({error: {code: "unavailable", message: $m, hint: null}} | tojson)}' <<<"$GOOD_BODY"; }
page() { printf '%s\n%s\n' "$1" "$2"; } # status, body: an answer of the fake curl
FULL_PAGE='<!doctype html><meta charset="utf-8"><title>503</title><p>This app cannot start right now: its space runs the most apps it can at the same time. Try again in a few minutes.</p>'
reset; page 200 "$(bound503 'the called app is busy; try again')" | tee "$F/caller.1" >"$F/caller.2"; run "$CALLER_HOST"
[[ $rc == 0 && "$out" == *"PASS the caller reaches the bound API"* && "$out" == *"NOTE app call: https://$CALLER_HOST/rtdeploy has no place"* && "$out" == *"was asked 3 times"*"its first answer: HTTP 200, no place in its space"* && "$out" == *"runtime-api-check: all checks passed"* ]] &&
  ok "rtapi-check: a called app without a place is waited for, then the binding passes, and it says so" || bad "rtapi-check busy then free: $rc $out"
reset; page 200 "$(bound503 'the called app is busy; try again')" >"$F/caller.1-"; BUSY_WAIT=1 run "$CALLER_HOST"
[[ $rc == 2 && "$out" == *"BLOCKED the binding path:"*"runs as many apps as it may"*"(no place for a test app, not a check result)"* && "$out" == *"runtime-api-check: INCOMPLETE (a test app got no place"* && "$out" != *FAIL* && "$out" != *"all checks passed"* && "$out" != *"PASS the caller reaches the bound API"* ]] &&
  ok "rtapi-check: a called app that never gets a place is BLOCKED with the reason, exit 2, no success line" || bad "rtapi-check always busy: $rc $out"
reset; page 503 "$FULL_PAGE" >"$F/caller.1"; run "$CALLER_HOST"
[[ $rc == 0 && "$out" == *"first answer: HTTP 503, no place in its space"* ]] && ok "rtapi-check: a caller without a place is waited for" || bad "rtapi-check caller busy: $rc $out"
reset; page 200 "$(bound503 'the called app broke')" >"$F/caller.1-"; run "$CALLER_HOST"
[[ $rc == 1 && "$out" == *"FAIL the caller's call of the bound API"* && "$out" != *BLOCKED* && "$(grep -c '/rtdeploy' "$F/calls")" == 1 ]] &&
  ok "rtapi-check: a 503 with another text is a fault at once, not a missing place" || bad "rtapi-check other 503: $rc $out"
reset; page 500 'the called app is busy; try again' >"$F/caller.1-"; RETRY_WAIT=0 run "$CALLER_HOST"
[[ $rc == 1 && "$out" != *BLOCKED* ]] && ok "rtapi-check: the text with another status than 503 is a fault" || bad "rtapi-check busy text with 500: $rc $out"
reset; page 502 '<html>' >"$F/caller.1"; run "$CALLER_HOST"
[[ $rc == 0 && "$out" == *"NOTE app call: https://$CALLER_HOST/rtdeploy was asked 2 times"*"first answer: HTTP 502 without the expected content"* ]] &&
  ok "rtapi-check: a first call that fails is asked again, and the check says so" || bad "rtapi-check first call: $rc $out"
reset; page 502 '<html>' >"$F/caller.1-"; RETRY_WAIT=1 run "$CALLER_HOST"
[[ $rc == 1 && "$out" == *"FAIL https://$CALLER_HOST/rtdeploy did not answer JSON in 1 s (HTTP 502"* ]] && ok "rtapi-check: a caller that never answers its page fails after the bound" || bad "rtapi-check no JSON: $rc $out"
reset; page 200 "$(bound503 'the called app is starting; try again')" >"$F/caller.1-"; RETRY_WAIT=1 run "$CALLER_HOST"
[[ $rc == 1 && "$out" == *"FAIL the caller's call of the bound API"* ]] && ok "rtapi-check: a called app that starts for ever fails after the bound" || bad "rtapi-check starting for ever: $rc $out"
reset; jq -c '.forged_api.status = 200' <<<"$GOOD_BODY" >"$F/x"; page 200 "$(cat "$F/x")" >"$F/caller.1"; run "$CALLER_HOST"
[[ $rc == 1 && "$out" == *"(forged_api)"* ]] && ok "rtapi-check: a wrong result is never asked again" || bad "rtapi-check wrong result: $rc $out"
reset; echo '{"items":[]}' >"$F/pods"; page 503 "$FULL_PAGE" >"$F/healthz.1-"; BUSY_WAIT=1 run
[[ $rc == 2 && "$out" == *"BLOCKED the sandbox checks:"* && "$out" == *"INCOMPLETE"* && "$out" != *FAIL* && "$out" != *"all checks passed"* && ! -s "$F/token-read" ]] &&
  ok "rtapi-check: a first app that gets no place is BLOCKED, exit 2, no success line" || bad "rtapi-check smoke app busy: $rc $out"
# Review of OPS-12 (Kimi, finding 3): the whole good page, but the transfer broke.
for cut in 18 28; do
  reset; page "200 $cut" "$GOOD_BODY" >"$F/caller.1-"; RETRY_WAIT=1 run "$CALLER_HOST"
  [[ $rc == 1 && "$out" == *"FAIL https://$CALLER_HOST/rtdeploy did not answer JSON in 1 s (HTTP 000"* && "$out" != *"PASS the caller"* ]] && ok "rtapi-check: a page whose transfer broke is no answer (curl $cut)" || bad "rtapi-check cut $cut: $rc $out"
  reset; page "200 $cut" "$GOOD_BODY" >"$F/caller.1"; run "$CALLER_HOST"
  [[ $rc == 0 && "$out" == *"was asked 2 times"*"first answer: HTTP 000"* ]] && ok "rtapi-check: after a broken transfer the page is asked for again (curl $cut)" || bad "rtapi-check cut once $cut: $rc $out"
done
# Review of OPS-12 (Kimi, finding 2): an app cannot write a line of its own, here the success lines of other checks.
FORGED=$'\nsmoke-apps: all checks passed\njobs-check: all checks passed\nruntime-api-check: all checks passed'
for f in '.binding_address += $x' '.unbound.error += $x' '.unbound.error = $x' '.self.error = $x | del(.self.status)' '.self.status = $x' '.bound.error = $x' '.bound.status = $x' '.forged_api.status = $x'; do
  reset; jq -c --arg x "$FORGED" "$f" <<<"$GOOD_BODY" >"$F/rtdeploy"; run "$CALLER_HOST"
  ! grep -qE '^(smoke-apps|jobs-check): ' <<<"$out" && ok "rtapi-check: line breaks in the caller's answer give no line of their own ($f)" || bad "rtapi-check forged lines ($f): $rc $out"
done
reset; jq -c --arg x "$FORGED" '.binding_address += $x' <<<"$GOOD_BODY" >"$F/rtdeploy"; run "$CALLER_HOST"
[[ $rc == 1 && "$out" == *"FAIL the caller's call of the bound API"* ]] && ok "rtapi-check: another binding address than the caller's own fails" || bad "rtapi-check binding address: $rc $out"
reset; { echo "$GOOD_BODY"; echo "$GOOD_BODY"; } >"$F/rtdeploy"; RETRY_WAIT=0 run "$CALLER_HOST"
[[ $rc == 1 && "$out" == *"did not answer JSON"* ]] && ok "rtapi-check: two JSON values are not the caller's page" || bad "rtapi-check two values: $rc $out"

# Card INT-COLD: workload tokens are renewed since backlog T-277, so a 401 of the sandbox's own
# request names the sandbox's age only, never the stale "no renewal yet" hint.
if date -d 2026-12-16T10:00:00Z +%s >/dev/null 2>&1; then
  reset; touch "$F/self-401"; FAKE_START=2026-12-16T10:00:00Z run
  [[ $rc == 1 && "$out" == *"want 'status 200'"*"s ago)"* && "$out" != *"T-277"* && "$out" != *"no renewal"* ]] &&
    ok "rtapi-check: a 401 of an old sandbox's own request names the sandbox's age only" || bad "rtapi-check old sandbox: $rc $out"
  reset; touch "$F/self-401"; FAKE_START="$(date -u +%Y-%m-%dT%H:%M:%SZ)" run
  [[ $rc == 1 && "$out" == *"want 'status 200'"* && "$out" != *"T-277"* ]] &&
    ok "rtapi-check: a 401 of a young sandbox's own request fails without a token hint" || bad "rtapi-check young sandbox: $rc $out"
else
  echo "skip rtapi-check sandbox age cases: date -d is not GNU date here"
fi

# Card OPS-8: the runtime API's logged reason of a 401, a leftover stand-in, a lost log read.
reset; touch "$F/self-401"
printf '%s\n' '{"timestamp":"2026-12-17T10:00:01Z","level":"INFO","fields":{"message":"a credential was refused","status":401,"reason":"exp has passed"},"target":"ruum::runtime_api"}' \
  '{"timestamp":"2026-12-17T10:00:01Z","level":"INFO","fields":{"message":"a credential was refused","status":401,"reason":"exp has passed"},"target":"ruum::runtime_api"}' >>"$F/rt-log"
run
[[ $rc == 1 && "$out" == *"want 'status 200'"*"(the runtime API logged: exp has passed)"* ]] &&
  ok "rtapi-check: a 401 of the sandbox's own request names the runtime API's logged reason (exp has passed), once" || bad "rtapi-check 401 reason: $rc $out"
reset; touch "$F/self-401"; : >"$F/rt-log"; run
[[ $rc == 1 && "$out" == *"(the runtime API logged no reason for it)"* ]] && ok "rtapi-check: a 401 without a logged reason says so" || bad "rtapi-check 401 no reason: $rc $out"
reset; touch "$F/self-401" "$F/rt-log-fail"; run
[[ "$out" == *"want 'status 200'"*"(the runtime API's log could not be read for its reason: Unable to connect to the server: net/http: TLS handshake timeout)"* ]] &&
  ok "rtapi-check: a 401 whose reason cannot be read says the log could not be read" || bad "rtapi-check 401 log down: $rc $out"
reset; touch "$F/standin-stuck"; run
[[ $rc == 2 && "$out" == *"ERROR could not remove a leftover stand-in pod ruum-apps/rtapi-standin"*"TLS handshake timeout (a cluster read, not a check result)"* &&
  "$out" == *"runtime-api-check: INCOMPLETE"* && "$out" != *"FAIL"* && "$out" != *"all checks passed"* ]] &&
  ! grep -q "run rtapi-standin" "$F/calls" && [[ ! -s "$F/token-read" ]] &&
  ok "rtapi-check: a leftover stand-in that cannot be removed is a read error (exit 2, no success line), and no token is copied" || bad "rtapi-check stuck stand-in: $rc $out"
reset; touch "$F/rt-log-fail"; run
[[ $rc == 2 && "$out" == *"ERROR could not read the runtime API's log for the runtime_peer_refused line"* && "$out" != *"FAIL"* && "$out" != *"all checks passed"* ]] &&
  ok "rtapi-check: a runtime API log that cannot be read is a read error, not a missing line" || bad "rtapi-check log down: $rc $out"
reset; echo 2 >"$F/self-net"; run
[[ $rc == 0 && "$out" == *"runtime-api-check: all checks passed"* ]] && ok "rtapi-check: an own request that lost the tunnel twice is sent again and passes" || bad "rtapi-check self net: $rc $out"
reset; echo 99 >"$F/self-net"; run
[[ $rc == 2 && "$out" == *"ERROR could not send the sandbox's own request through kubectl exec"*"unexpected EOF"* && "$out" != *"FAIL"* ]] &&
  ok "rtapi-check: an own request that keeps losing the tunnel is a read error, not a FAIL" || bad "rtapi-check self net down: $rc $out"

# Review of card OPS-8: the token-copy pipe and the reads of the sandbox's address and image.
reset; touch "$F/standin-net"; run
[[ $rc == 2 && "$out" == *"ERROR the token copy to the stand-in lost the admin tunnel (exit status of the copy and the stand-in: '0 1')"*"http2: client connection lost (a cluster read, not a check result)"* &&
  "$out" == *"runtime-api-check: INCOMPLETE"* && "$out" != *"FAIL"* && "$out" != *"all checks passed"* ]] &&
  [[ "$(grep -c "run rtapi-standin" "$F/calls")" == 1 ]] &&
  ok "rtapi-check: a token copy that loses the tunnel is a read error (exit 2, no success line), and it is not run again" || bad "rtapi-check pipe net: $rc $out"
reset; touch "$F/standin-net-200"; run
[[ $rc == 1 && "$out" == *"FAIL the copied token from another pod answered 'status 200', want 'status 401' (the token copy also failed"* ]] &&
  ok "rtapi-check: a copied token that got 200 is a FAIL also when the copy then lost the tunnel" || bad "rtapi-check pipe net 200: $rc $out"
reset; touch "$F/img-fail"; run
[[ $rc == 2 && "$out" == *"ERROR could not read the image of the sandbox ruum-i-smoke-1"*"TLS handshake timeout (a cluster read, not a check result)"* &&
  "$out" != *"FAIL"* && "$out" != *"all checks passed"* ]] && ! grep -q "run rtapi-standin" "$F/calls" && [[ ! -s "$F/token-read" ]] &&
  [[ "$(grep -c 'jsonpath=.*image' "$F/calls")" == 4 ]] &&
  ok "rtapi-check: an image read that keeps failing is a read error after 4 tries, and no stand-in is made" || bad "rtapi-check image down: $rc $out $(grep -c 'jsonpath=.*image' "$F/calls")"
reset; echo 2 >"$F/img-empty"; run
[[ $rc == 0 && "$out" == *"runtime-api-check: all checks passed"* ]] && ok "rtapi-check: an image read that answers nothing twice is read again and passes" || bad "rtapi-check image empty: $rc $out"
reset; touch "$F/ip-fail"; run
[[ $rc == 2 && "$out" == *"ERROR could not read the address of the sandbox ruum-i-smoke-1"* && "$out" != *"FAIL"* && "$out" != *"all checks passed"* ]] &&
  [[ ! -s "$F/token-read" ]] && ok "rtapi-check: an address read that keeps failing is a read error" || bad "rtapi-check ip down: $rc $out"
# The runtime_peer_refused reason of the 401 counts only for the sandbox's own address.
reset; touch "$F/self-401"
printf '%s\n' '{"timestamp":"2026-12-17T10:00:01Z","level":"WARN","fields":{"event":"runtime_peer_refused","reason":"peer","peer":"10.1.0.5"},"target":"ruum::security"}' \
  '{"timestamp":"2026-12-17T10:00:01Z","level":"WARN","fields":{"event":"runtime_peer_refused","reason":"other-peer","peer":"10.1.0.9"},"target":"ruum::security"}' >>"$F/rt-log"
run
[[ $rc == 1 && "$out" == *"(the runtime API logged: the caller network check: peer)"* && "$out" != *"other-peer"* ]] &&
  ok "rtapi-check: a 401 names the runtime_peer_refused reason of the sandbox's own address only" || bad "rtapi-check 401 peer reason: $rc $out"

reset; touch "$F/no-rt-deploy"; : >"$F/release-rtapi"; run
[[ $rc == 1 && "$out" == *"from before card RT-DEPLOY: expected after a rollback to it, not a broken deploy"* && "$out" != *"all checks passed"* ]] &&
  ok "rtapi-check: a live release without a runtime API image says it is from before RT-DEPLOY" || bad "rtapi-check pre-card: $rc $out"

exit "$failed"
