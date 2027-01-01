#!/usr/bin/env bash
# Tests of ops/always-on-check.sh (card LR-5b), offline with a fake kubectl and curl: the look changes
# nothing; --move evicts the pods of the app only, asks before it touches a node with a database, sends no
# request before the app is back, and always puts the node back; --watch-lost changes nothing and refuses a
# node with a disk. Exit 1 on any failure; prints ok/FAIL per check. Needs jq.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/always-on-check.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; sed 's/^/     /' "$TMP/out"; failed=1; }
F="$TMP/state"; mkdir -p "$TMP/bin" "$F"
A=22222222-2222-7222-8222-222222222222

# State: setting, node-pods (JSON items on node n1 next to the app), after (the app's pods after it was
# moved or lost, JSON items), gone (it was), fail-drain, unschedulable.
cat >"$TMP/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"; a="$*"
echo "$a" >>"$F/calls"
case "$a" in
  "-n ruum get deployment ruum-server -o json")
    jq -n --arg v "$(cat "$F/setting")" '{spec: {template: {spec: {containers: [{name: "server", env: [{name: "RUUM_APPS_ALWAYS_ON", value: $v}]}]}}}}' ;;
  "-n ruum-apps get pods -l ruum.managed=ruum-runtime,ruum.app=$FAKE_A,ruum.env=live -o json")
    if [[ -e "$F/lost" ]]; then n=$(($(cat "$F/lost") - 1)); echo "$n" >"$F/lost"; ((n > 0)) || touch "$F/gone"; fi
    if [[ -e "$F/gone" ]]; then cat "$F/after"; else cat "$F/before"; fi ;;
  "get pods -A --field-selector spec.nodeName=n1 -o json")
    jq -s '{items: (.[0].items + .[1])}' "$F/before" "$F/node-pods" ;;
  "get node n1 -o jsonpath={.spec.unschedulable}") cat "$F/unschedulable" ;;
  "cordon n1") touch "$F/cordoned" ;;
  "uncordon n1") rm -f "$F/cordoned" ;;
  "drain n1 --pod-selector ruum.managed=ruum-runtime,ruum.app=$FAKE_A,ruum.env=live "*)
    [[ -e "$F/cordoned" ]] || { echo "not cordoned" >&2; exit 1; }
    [[ ! -e "$F/fail-drain" ]] || { echo "error: eviction blocked" >&2; exit 1; }
    touch "$F/gone" ;;
  *) echo "fake kubectl: unexpected $a" >&2; exit 1 ;;
esac
FAKE
cat >"$TMP/bin/curl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"; out=/dev/null
echo "curl" >>"$F/calls"
while [[ $# -gt 0 ]]; do if [[ "$1" == -o ]]; then out="$2"; shift; fi; shift; done
echo "<p>awake</p>" >"$out"; printf 200
FAKE
chmod +x "$TMP/bin/"*

pod() { # pod <uid> <name> <node> <Ready: True or False> [<extra JSON of the pod>]
  local x="${5:-}"
  [[ -n "$x" ]] || x='{}'
  jq -nc --arg u "$1" --arg n "$2" --arg o "$3" --arg r "$4" --argjson x "$x" \
    '{metadata: {uid: $u, name: $n, namespace: "ruum-apps", labels: {}}, spec: {nodeName: $o}, status: {phase: "Running", conditions: [{type: "Ready", status: $r}]}} * $x'
}
items() { jq -sc '{items: .}'; }
reset() {
  rm -rf "${F:?}"/*
  echo on >"$F/setting"; : >"$F/unschedulable"; : >"$F/calls"
  pod u1 app-1 n1 True | items >"$F/before"
  pod u2 app-2 n2 True | items >"$F/after"
  pod u3 edge-1 n1 True '{"metadata":{"namespace":"edge"}}' | jq -sc . >"$F/node-pods"
}
with_database() { pod u4 pg-1 n1 True '{"metadata":{"namespace":"data","labels":{"cnpg.io/cluster":"pg"}}}' | jq -sc . >"$F/node-pods"; }
run() {
  rc=0
  PATH="$TMP/bin:$PATH" FAKE_STATE="$F" FAKE_A="$A" RUUM_ALWAYS_ON_WAIT="${W:-3}" RUUM_ALWAYS_ON_LOST_WAIT=3 RUUM_ALWAYS_ON_POLL=1 \
    KUBE_READ_PAUSE=0 bash "$CHECK" --app "$A" --host awake.team.apps.ruum.test --body awake "$@" >"$TMP/out" 2>&1 || rc=$?
}
want() { # want <rc> <text in the output> <what>
  if [[ "$rc" == "$1" ]] && grep -qF -- "$2" "$TMP/out"; then ok "$3"; else bad "$3 (exit $rc)"; fi
}
changed() { grep -q '^cordon\|^drain\|^uncordon\|delete' "$F/calls"; }

reset; run
want 0 'all checks passed (look)' "an app that runs passes the look"
if changed; then bad "the look changed something"; else ok "the look changes nothing"; fi
reset; echo off >"$F/setting"; run
want 1 'RUUM_APPS_ALWAYS_ON is not on' "the setting off fails"
reset; { pod u1 app-1 n1 True; pod u5 app-5 n2 True; } | items >"$F/before"; run
want 1 'has 2 live pods' "two pods of the app fail"
reset; with_database; run
want 0 'a DATABASE with its data on this node: data/pg-1' "the look names the database on the node"

reset; run --move n1
want 0 'app-2 is ready on the node n2' "the app comes back on another node"
grep -qF 'moves with --move: ruum-apps/app-1' "$TMP/out" && grep -qF 'stays: edge/edge-1' "$TMP/out" &&
  ok "it says what moves and what stays" || bad "what moves and what stays"
[[ ! -e "$F/cordoned" && "$(grep -c '^uncordon' "$F/calls")" == 1 ]] && ok "the node is back in scheduling" || bad "the node stays out"
# A visit would start the app too: no request before the new pod is there.
[[ "$(sed -n '/^drain/,$p' "$F/calls" | sed -n 2p)" == *"get pods"* ]] && ! sed '/^drain/,$d' "$F/calls" | grep -q curl &&
  ok "no request before the app is back" || bad "a request before the app is back"
reset; run --move n2
want 2 'the app is on the node n1, not on n2' "another node than the app's stops"
if changed; then bad "a wrong node changed something"; else ok "and nothing changes"; fi
reset; with_database; run --move n1
want 2 'Add --node-has-data' "a node with a database stops"
if changed; then bad "a node with a database was touched"; else ok "and nothing changes"; fi
reset; pod u6 zot-0 n1 True '{"spec":{"volumes":[{"persistentVolumeClaim":{"claimName":"x"}}]}}' | jq -sc . >"$F/node-pods"; run --move n1
want 2 'has a disk on this node: ruum-apps/zot-0' "so does another pod with a disk"
reset; with_database; run --move n1 --node-has-data
want 0 'all checks passed (move)' "the person can go on after the list"
reset; echo true >"$F/unschedulable"; run --move n1
want 2 'out of scheduling already' "a node that somebody works on stops"
if changed; then bad "the node of somebody else was touched"; else ok "and it stays as it was"; fi
reset; touch "$F/fail-drain"; run --move n1
want 1 'eviction blocked' "a failed eviction fails"
[[ ! -e "$F/cordoned" ]] && ok "and the node is back in scheduling" || bad "the node stays out after a failed eviction"
reset; echo '{"items":[]}' >"$F/after"; run --move n1
want 1 'no ready pod of the app on another node' "an app that stays down fails"
[[ ! -e "$F/cordoned" ]] && ok "and the node is back in scheduling" || bad "the node stays out after a failure"
reset; pod u2 app-2 n2 False | items >"$F/after"; run --move n1
want 1 'no ready pod' "a pod that is not ready does not count"
reset; pod u2 app-2 n1 True | items >"$F/after"; run --move n1
want 1 'no ready pod' "a pod on the same node does not count"

reset; echo 2 >"$F/lost"; run --watch-lost n1
want 0 'all checks passed (watch-lost)' "the watch sees the app on another node"
if changed; then bad "the watch changed something"; else ok "the watch changes nothing"; fi
reset; with_database; run --watch-lost n1
want 2 'do not switch it off' "the watch refuses a node with a database"

reset; for args in "--move" "--move n1 --watch-lost n1" "--what" "--move N1;x"; do
  # shellcheck disable=SC2086 # the words are the arguments
  run $args
  [[ $rc == 2 ]] && ! grep -q . "$F/calls" && ok "bad arguments stop: $args" || bad "bad arguments: $args (exit $rc)"
done
exit "$failed"
