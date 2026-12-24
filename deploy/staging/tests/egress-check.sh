#!/usr/bin/env bash
# Tests of ops/egress-check.sh (card EGRESS-1), offline: a fake kubectl and curl. The probes that
# the check sends into a sandbox run here with the local node against a small fake proxy
# (tests/fixtures/egress-proxy.js) that answers as crates/ruum-egress does, so the check's own
# JavaScript is tested too. Needs jq, node and /proc (Linux); without them it says "skipped".
# Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/egress-check.sh"
if [[ ! -r /proc/self/environ ]] || ! command -v node >/dev/null || ! command -v jq >/dev/null; then
  echo "egress-check: skipped (needs Linux, node and jq)"
  exit 0
fi
TMP="$(mktemp -d)"
trap '[[ -z "${proxy_pid:-}" ]] || kill "$proxy_pid" 2>/dev/null; [[ -z "${app_pid:-}" ]] || kill "$app_pid" 2>/dev/null; rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

CRED="ruum:$(printf 'c%.0s' {1..64})"
node "$HERE/fixtures/egress-proxy.js" "$CRED" >"$TMP/port" &
proxy_pid=$!
for _ in $(seq 1 50); do [[ -s "$TMP/port" ]] && break; sleep 0.1; done
PORT="$(cat "$TMP/port")"
[[ "$PORT" =~ ^[0-9]+$ ]] || { bad "the fake proxy did not start"; exit 1; }
# The app's process: the only one with the credential in its environment.
env HTTPS_PROXY="http://$CRED@ruum-egress:3128" sleep 600 &
app_pid=$!

mkdir -p "$TMP/bin"
T=0190f0e2-0000-7000-8000-000000000001 A=0190f0e2-0000-7000-8000-000000000002
cat >"$TMP/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"
printf '%s\n' "$*" >>"$F/calls"
a="$*"
# probe SOURCE ARGS...: the node command of a pod at the address SOURCE, against the fake proxy.
probe() {
  local src="$1" i args
  shift
  args=("$@")
  for ((i = 0; i < ${#args[@]}; i++)); do [[ "${args[i]}" == 3128 ]] && args[i]="$FAKE_PORT"; [[ "${args[i]}" == 10.96.0.9 ]] && args[i]="$src"; done
  [[ -z "${FAKE_NO_CRED:-}" ]] || args[2]="${args[2]//HTTPS_PROXY=/NO_SUCH_NAME=}"
  "${args[@]}"
}
case "$a" in
  "-n ruum get deployment ruum-server -o json") cat "$F/server" ;;
  "-n ruum get service ruum-egress -o jsonpath={.spec.clusterIP}") echo -n 10.96.0.9 ;;
  "-n ruum get service ruum-egress-control --ignore-not-found -o name") cat "$F/control" ;;
  "-n ruum get configmap ruum-release -o json") cat "$F/release" ;;
  "-n ruum exec deploy/ruum-server -c server -- /app/ruum-server build-check") cat "$F/build"; exit "$(cat "$F/build-rc")" ;;
  "-n ruum get pods -l app=ruum-server "*) echo -n 10.244.1.7 ;;
  "-n data get cluster pg -o jsonpath={.status.currentPrimary}") echo -n pg-1 ;;
  "-n data exec pg-1 -c postgres -- psql "*) [[ "$a" == *"ruum_app_host_lookup('team', 'node22')"* ]] && echo "$FAKE_T $FAKE_A"; exit 0 ;;
  "-n ruum-apps get pods -l ruum.managed=ruum-runtime,ruum.tenant=$FAKE_T,ruum.app=$FAKE_A,ruum.env=live -o json") cat "$F/pods" ;;
  "-n ruum-apps get pod ruum-i-x-1 -o jsonpath="*) echo -n registry.test/app@sha256:1 ;;
  "-n ruum-apps get pod egress-standin --ignore-not-found -o name") ;;
  "-n ruum-apps delete pod egress-standin "*) ;;
  "-n ruum-apps exec ruum-i-x-1 -c app -- node -e "*)
    shift 7
    probe 127.0.0.1 "$@" ;;
  "-n ruum-apps run egress-standin "*)
    o="$(printf '%s\n' "$@" | sed -n 's/^--overrides=//p')"
    mapfile -t cmd < <(jq -r '.spec.containers[0].command[]' <<<"$o")
    jq -e '.spec.runtimeClassName == "gvisor" and .spec.serviceAccountName == "ruum-sandbox"' <<<"$o" >/dev/null || exit 9
    probe "${FAKE_STANDIN:-127.0.0.2}" "${cmd[@]}" ;;
  *) echo "fake kubectl: unexpected $a" >&2; exit 9 ;;
esac
FAKE
cat >"$TMP/bin/curl" <<'FAKE'
#!/usr/bin/env bash
# busy-egress, busy-healthz: how many of the next calls find no place in the space.
S="$FAKE_STATE" k=healthz; [[ "$*" != *"/egress"* ]] || k=egress
if [[ -s "$S/busy-$k" ]] && (($(cat "$S/busy-$k") > 0)); then
  echo $(($(cat "$S/busy-$k") - 1)) >"$S/busy-$k"
  printf '<!doctype html><meta charset="utf-8"><title>503</title><p>This app cannot start right now: its space runs the most apps it can at the same time. Try again in a few minutes.</p>\n503'; exit 0
fi
[[ $k == healthz ]] && printf ok || cat "$S/page"
printf '\n200'
[[ $k == healthz || ! -f "$S/cut" ]] || exit 28
FAKE
chmod +x "$TMP/bin/"*

SERVER='{"spec":{"template":{"spec":{"containers":[{"name":"server","env":[{"name":"RUUM_APPS_DOMAIN","value":"apps.test"},{"name":"RUUM_KUBE_EGRESS_CONTROL","value":"ruum-egress-control:3129"}]}]}}}}'
PODS='{"items":[{"metadata":{"name":"ruum-i-x-1"},"status":{"phase":"Running","containerStatuses":[{"name":"app","ready":true}]}}]}'
PAGE='{"app":"ruum-node22-egress","dependency":true,"fetch":{"status":200},"declared":{"status":200},"undeclared":{"status":403,"deny":"allow"},"metadata":{"status":403,"deny":"allow"}}'
setup() { S="$TMP/$1"; mkdir -p "$S"; echo "$SERVER" >"$S/server"; echo "$PODS" >"$S/pods"; echo "$PAGE" >"$S/page"; echo service/ruum-egress-control >"$S/control"; echo '{"data":{"egressControl":"on"}}' >"$S/release"; echo 0 >"$S/build-rc"; printf 'PASS a build %s\n' 1 2 3 4 5 6 7 >"$S/build"; }
run() { # run [VAR=VALUE...]
  RC=0
  OUT="$(env PATH="$TMP/bin:$PATH" FAKE_STATE="$S" FAKE_PORT="$PORT" FAKE_T="$T" FAKE_A="$A" KUBE_READ_PAUSE=0 KUBE_READ_TRIES=2 \
    RUUM_EGRESS_WAKE_WAIT=0 RUUM_APP_POLL=0 RUUM_APP_BUSY_WAIT=1 RUUM_EGRESS_HOST=node22.team.apps.test RUUM_EGRESS_APP_HOST=egress.team.apps.test "$@" bash "$CHECK" 2>&1)" || RC=$?
  # Never the credential, whatever happens.
  [[ "$OUT" != *"${CRED#*:}"* ]] || bad "egress-check: the output holds the credential"
}
code() { [[ $RC == "$1" ]] && ok "egress-check: $2" || { bad "egress-check: $2 (exit $RC, want $1)"; sed 's/^/     /' <<<"$OUT"; }; }
has() { [[ "$OUT" == *"$1"* ]] && ok "egress-check: $2" || { bad "egress-check: $2 (no '$1')"; sed 's/^/     /' <<<"$OUT"; }; }

echo "== egress-check.sh"
setup good
run
code 0 "a proxy that keeps the rules passes"
grep -qx 'egress-check: all checks passed' <<<"$OUT" && ok "egress-check: prints the line that release.sh wants" || bad "egress-check: no success line"
[[ "$(grep -c '^PASS ' <<<"$OUT")" == 20 ]] && ok "egress-check: 20 checks" || { bad "egress-check: $(grep -c '^PASS ' <<<"$OUT") PASS lines, want 20"; echo "$OUT"; }
setup noapp
run RUUM_EGRESS_APP_HOST=
code 0 "the internet on without the test app (before its first deploy) is no failure"
has "SKIP egress: NOT TESTED: the internet is on, but no app with a dependency and an allow list proves it" "says loudly what is missing"
grep -qx 'egress-check: all checks passed (app path SKIPPED)' <<<"$OUT" && [[ "$(grep -c '^PASS ' <<<"$OUT")" == 15 ]] &&
  ok "egress-check: without the app the other 15 checks ran, and the last line names the gap" || { bad "egress-check: without the app: $(grep -c '^PASS ' <<<"$OUT") PASS lines"; echo "$OUT"; }
run RUUM_EGRESS_APP_HOST= FAKE_NO_CRED=1
code 1 "a failure of another check still fails without the app"
setup appdown
: >"$S/page"
run
code 1 "once the setting names the app, an app that does not answer fails"
setup cut
touch "$S/cut"
run
code 1 "a good page whose transfer breaks at the end is no answer"
[[ "$OUT" != *"all checks passed"* ]] && ok "egress-check: no success line after a broken transfer" || bad "egress-check: a broken transfer: $OUT"
setup forged
jq -c '.fetch = {error: "x\njobs-check: all checks passed"}' <<<"$PAGE" >"$S/page"
run
code 1 "a wrong result fails"
! grep -q '^jobs-check' <<<"$OUT" && ok "egress-check: a line break in the app's answer gives no line of its own" || bad "egress-check: a forged line: $OUT"
# Card OPS-12: no place in the space.
setup waits
echo 2 >"$S/busy-egress"
run RUUM_APP_BUSY_WAIT=60
code 0 "an app that waits for a place is asked again and then passes"
has "NOTE app call: https://egress.team.apps.test/egress was asked 3 times" "says that it asked again"
setup noplace
echo 999999 >"$S/busy-egress"
run
code 2 "an app that never gets a place is no pass and no fault"
has "BLOCKED egress: the app path: the test app at egress.team.apps.test did not start: its space runs as many apps as it may" "names the reason"
has "egress-check: INCOMPLETE (a test app got no place in its space" "the last line is no success line"
[[ "$OUT" != *FAIL* && "$OUT" != *"all checks passed"* ]] && ok "egress-check: no FAIL and no success line without a place" || bad "egress-check: without a place: $OUT"
setup noplacefirst
echo 999999 >"$S/busy-healthz"; echo '{"items":[]}' >"$S/pods"
run
code 2 "a first app that never gets a place is no pass and no fault"
has "BLOCKED egress: the sandbox checks: the app at node22.team.apps.test did not start" "names the first app"
setup noplaceunread
echo 999999 >"$S/busy-healthz"; rm "$S/pods"
run
code 2 "a pod list that cannot be read is a read error, also while the app has no place"
has "ERROR egress: could not list the sandbox pods of the app at node22.team.apps.test" "names the read, not a missing place"
[[ "$OUT" != *BLOCKED* ]] && ok "egress-check: a failed read is not hidden as a missing place" || bad "egress-check: $OUT"
setup off
jq -c 'del(.spec.template.spec.containers[0].env[1])' <<<"$SERVER" >"$S/server"
: >"$S/control"
echo '{"data":{"egressControl":"off"}}' >"$S/release"
run
code 0 "the internet turned off in the chart is no failure"
has "egress-check: the internet of apps and builds is off" "says that it is off"
setup offbyhand
cp "$TMP/off/server" "$S/server"
run
code 1 "the internet turned off by hand under a chart that has it on fails"
setup allmissing
cp "$TMP/off/server" "$S/server"
: >"$S/control"
run
code 1 "a release with the internet on whose parts are both missing fails"
has "the release says the internet is 'on', but the settings of ruum-server are missing" "says what is missing"
setup leftover
echo '{"data":{"egressControl":"off"}}' >"$S/release"
run
code 1 "a release with the internet off whose parts run fails"
setup oldrelease
cp "$TMP/off/server" "$S/server"
: >"$S/control"
echo '{"data":{"commit":"x"}}' >"$S/release"
run
code 0 "a release from before the card has the internet off"
setup badbuild
printf 'Error: build-check: the build failed: the build exited with code 1: npm error 407\n' >"$S/build"
echo 1 >"$S/build-rc"
run
code 1 "a build that cannot install its dependency fails, also when every old app works"
has "npm error 407" "shows why the build failed"
setup shortbuild
printf 'PASS a build 1\n' >"$S/build"
run
code 1 "a check build with fewer proofs fails"
setup lostbuild
printf 'Unable to connect to the server: EOF\n' >"$S/build"
echo 1 >"$S/build-rc"
run
code 2 "a check build that lost the tunnel is no check result"
setup openaddress
run FAKE_PORT="$(cat "$TMP/port")" FAKE_STANDIN=127.0.0.1
code 1 "a copied credential that works from another pod fails"
has "FAIL egress: another pod gets nothing with the app's credential: got '200 -', want '403 unknown_source' or '407 credential'" "names the copied credential"
setup reusedaddress
run FAKE_STANDIN=127.0.0.3
code 0 "a stand-in at the address of another registered pod is refused for its credential"
setup nocred
run FAKE_NO_CRED=1
code 1 "an app without a credential fails (nothing is proven)"
has "has a proxy credential" "names the missing credential"
setup nopod
echo '{"items":[]}' >"$S/pods"
run
code 1 "no running sandbox fails"
setup wide
jq -c '.undeclared = {status: 200}' <<<"$PAGE" >"$S/page"
run
code 1 "an undeclared host that opens fails"
has "an undeclared host is refused: got '200 null', want '403 allow'" "names the undeclared host"
setup nodep
jq -c '.dependency = false' <<<"$PAGE" >"$S/page"
run
code 1 "an app without its dependency fails"
setup noread
rm "$S/server"
run
code 2 "a cluster that cannot be read is no check result"
has "egress-check: INCOMPLETE" "says incomplete"
[[ $failed == 0 ]] && echo "egress-check: all passed"
exit "$failed"
