#!/usr/bin/env bash
# Tests of ops/nats-remove.sh (card O-NATS), offline with a fake kubectl and a fake helm that keep
# a small cluster in files. `workload` removes the release, waits for its pods and never touches
# the volume; `volume` deletes only with --delete, only a store that its own listing proves empty,
# and never on a read that failed or a log that was cut. The check pod's command runs for real,
# on a folder in place of the volume. Needs jq. Exit 1 on any failure.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/../ops/nats-remove.sh"
TMP="$(mktemp -d)"
trap 'chmod -R u+rwx "$TMP"; rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   nats-remove: %s\n' "$*"; }
bad() { printf 'FAIL nats-remove: %s\n' "$*"; failed=1; }
mkdir -p "$TMP/bin"
cat >"$TMP/bin/helm" <<'FAKE'
#!/usr/bin/env bash
echo "helm $*" >>"$S/calls"
[[ "${FAKE_FAIL:-}" != "helm $1" ]] || { echo "Unable to connect to the server: EOF" >&2; exit 1; }
case "$1" in
  list) [[ "${FAKE_EMPTY:-}" != releases ]] || exit 0; jq -Rnc '[inputs | select(. != "") | {name: .}]' "$S/releases" ;;
  uninstall)
    : >"$S/releases"
    [[ -n "${FAKE_PODS_STAY:-}" ]] || : >"$S/pods"
    [[ -z "${FAKE_CLAIM_GOES:-}" ]] || echo '{"items":[]}' >"$S/pvc.json" ;;
esac
FAKE
cat >"$TMP/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
echo "kubectl $*" >>"$S/calls"
[[ "${1:-}" != -n ]] || shift 2
[[ -z "${FAKE_FAIL:-}" || "$1 ${2:-}" != "$FAKE_FAIL" ]] || { echo "Unable to connect to the server: EOF" >&2; exit 1; }
case "$1 ${2:-}" in
  "get namespace") [[ -e "$S/ns" ]] && echo namespace/nats; exit 0 ;;
  "get statefulsets") cat "$S/sts.json" ;;
  "get pvc") [[ "${FAKE_EMPTY:-}" == pvc ]] || cat "$S/pvc.json" ;;
  "get pods") [[ "${FAKE_EMPTY:-}" != pods ]] || exit 0; { cat "$S/pods"; [[ ! -e "$S/check.json" ]] || echo nats-volume-check; } | grep . | jq -Rnc '{items: [inputs | {metadata: {name: .}}]}' ;;
  "get "*.apps | "get "*.batch) jq -Rnc --arg k "$2" '{items: [inputs | select(startswith($k + " ")) | {metadata: {name: .}}]}' "$S/controllers" ;;
  "get resourcequota") jq -c "$([[ -n "${FAKE_QUOTA_LATE:-}" ]] && echo . || echo '.status.hard = .spec.hard')" "$S/quota.json" ;;
  "apply -f")
    cat >"$S/quota.json"
    [[ -z "${FAKE_POD_AT_CLOSE:-}" || "$(jq -r .spec.hard.pods "$S/quota.json")" != 0 ]] || echo late >"$S/pods" ;;
  "get pod")
    [[ -e "$S/check.json" ]] || exit 0
    case "$*" in *status.phase*)
      # FAKE_CHECK_ENDS: the check pod runs at the proof and is over when the namespace closes.
      if [[ -n "${FAKE_CHECK_ENDS:-}" && "$(jq -r .spec.hard.pods "$S/quota.json" 2>/dev/null)" == 0 ]]; then echo Succeeded; else echo "${FAKE_PHASE:-Running}"; fi ;; *) echo pod/nats-volume-check ;; esac ;;
  "create -f") cat >"$S/check.json"; cp "$S/check.json" "$S/check-made.json" ;;
  "logs nats-volume-check")
    cmd="$(jq -r '.spec.containers[0].command[2]' "$S/check.json")"
    cmd="${cmd% && sleep 900}"
    sh -c "${cmd//\/store/$S/store}" 2>&1 | sed "s#$S/store#/store#" | head -n "${FAKE_LOG_LINES:-1000}"
    [[ -z "${FAKE_POD_COMES:-}" ]] || echo other >"$S/pods"
    [[ -z "${FAKE_NEW_CLAIM:-}" ]] || sed -i.bak 's/uid-1/uid-2/' "$S/pvc.json" ;;
  "delete pod") rm -f "$S/check.json" ;;
  "delete pvc") echo '{"items":[]}' >"$S/pvc.json" ;;
  "delete namespace") rm -f "$S/ns" ;;
  "delete secret") ;;
  *) echo "fake kubectl: unexpected $*" >&2; exit 9 ;;
esac
FAKE
chmod +x "$TMP/bin/helm" "$TMP/bin/kubectl"

# cluster NAME installed|removed: a fresh fake cluster in $S, with an empty JetStream store.
cluster() {
  export S="$TMP/$1"
  mkdir -p "$S/store/jetstream"
  : >"$S/calls"; : >"$S/releases"; : >"$S/pods"; : >"$S/ns"; : >"$S/controllers"
  echo '{"items":[{"metadata":{"name":"nats-js-nats-0","uid":"uid-1"}}]}' >"$S/pvc.json"
  echo '{"items":[{"spec":{}}]}' >"$S/sts.json"
  if [[ "$2" == installed ]]; then echo nats >"$S/releases"; echo nats-0 >"$S/pods"; fi
}
# run [VAR=VALUE...] -- ARGS...: $OUT and $RC.
run() {
  local envs=()
  while [[ "$1" != -- ]]; do envs+=("$1"); shift; done
  shift
  RC=0
  OUT="$(env PATH="$TMP/bin:$PATH" KUBE_READ_PAUSE=0 KUBE_READ_TRIES=2 KUBE_POLL=0 ${envs[@]+"${envs[@]}"} bash "$SCRIPT" "$@" 2>&1)" || RC=$?
}
want() { # RC TEXT WHAT
  [[ $RC == "$1" && "$OUT" == *"$2"* ]] && ok "$3" || { bad "$3 (exit $RC, want $1 and '$2')"; sed 's/^/     /' <<<"$OUT" | tail -8; }
}
kept() { ! grep -qE 'delete (pvc|namespace)' "$S/calls" && ok "$1: nothing deleted" || bad "$1: deleted $(grep -E 'delete (pvc|namespace)' "$S/calls")"; }

echo "== nats-remove.sh workload"
cluster installed installed
run -- workload
want 0 "its volume stays" "the platform step uninstalls the release"
grep -q '^helm uninstall nats -n nats --wait' "$S/calls" && grep -q 'delete secret nats-auth' "$S/calls" && ok "the release and its Secret go" || bad "calls: $(cat "$S/calls")"
kept "workload"
: >"$S/calls"
run -- workload
want 0 "" "a second platform step has nothing to do and passes"
grep -q 'helm uninstall' "$S/calls" && bad "a second step uninstalls again" || ok "a second step uninstalls nothing"
cluster fresh removed
rm "$S/ns"
run -- workload
want 0 "" "a cluster without the namespace has nothing to remove"
is_read_only="$(grep -vE 'get namespace' "$S/calls")"
[[ -z "$is_read_only" ]] && ok "... and nothing else is asked of it" || bad "calls: $is_read_only"
cluster retention installed
echo '{"items":[{"spec":{"persistentVolumeClaimRetentionPolicy":{"whenDeleted":"Delete"}}}]}' >"$S/sts.json"
run -- workload
want 1 "deletes its volume claims with itself; nothing was removed" "a StatefulSet that takes its claims along is not uninstalled"
grep -q 'helm uninstall' "$S/calls" && bad "uninstalled all the same" || ok "nothing was uninstalled"
cluster claimgoes installed
run FAKE_CLAIM_GOES=1 -- workload
want 1 "volume claims of nats changed" "a claim that went with the uninstall stops the step"
cluster podsstay installed
run FAKE_PODS_STAY=1 -- workload
want 1 "are still in nats (pods/nats-0)" "the step stops while a NATS pod runs (its network policy goes next)"
cluster listfails installed
run FAKE_FAIL="helm list" -- workload
want 1 "cannot read the helm releases of nats: Unable to connect" "a failed read is not taken for 'no release'"

echo "== nats-remove.sh volume"
cluster proof removed
run -- volume
want 0 "proven: nats-js-nats-0 holds no stream and no file" "an empty JetStream store is proven empty"
[[ "$OUT" == *"dir /store/jetstream"* && "$OUT" == *"nothing deleted"* ]] && ok "the proof lists what the volume holds" || bad "no listing: $OUT"
kept "without --delete"
jq -e '.spec | .volumes[0].persistentVolumeClaim == {claimName: "nats-js-nats-0", readOnly: true} and .containers[0].volumeMounts[0].readOnly
  and .securityContext.runAsNonRoot and .automountServiceAccountToken == false and .containers[0].securityContext.capabilities.drop == ["ALL"]' "$S/check-made.json" >/dev/null &&
  ok "the check pod mounts the claim read-only and is a restricted pod" || bad "the check pod: $(cat "$S/check-made.json")"
run -- volume --delete
want 0 "deleted the namespace nats" "--delete deletes the proven claim and the namespace"
[[ "$(grep -nE 'delete pvc nats-js-nats-0' "$S/calls" | head -1 | cut -d: -f1)" -lt "$(grep -nE 'delete namespace nats' "$S/calls" | head -1 | cut -d: -f1)" ]] && ok "the claim goes before the namespace" || bad "order: $(cat "$S/calls")"
q="$(jq -c '[.spec.hard.pods, (.spec.hard | del(.pods) | map(. == "0") | all), (.spec.hard | has("count/statefulsets.apps") and has("persistentvolumeclaims"))]' "$S/quota.json")"
[[ "$q" == '["0",true,true]' ]] && ok "the namespace was closed for every pod, controller and claim" || bad "quota: $q"
order="$(grep -oE 'apply -f|create -f|delete pod|delete pvc' "$S/calls" | tr '\n' ' ')"
[[ "$order" == *"apply -f delete pod create -f apply -f delete pod delete pvc "* ]] && ok "closed, proven, fully closed, and only then the check pod and the claim go" || bad "order: $order"
run -- volume --delete
want 0 "nothing left to remove" "a second run has nothing to do"
cluster stream removed
mkdir -p "$S/store/jetstream/\$G/streams/orders"
run -- volume --delete
want 1 "holds a JetStream stream; refused" "a stream folder refuses, also an empty one"
kept "a stream"
cluster file removed
echo x >"$S/store/jetstream/left"
run -- volume --delete
want 1 "holds files, so it is not an empty store; refused" "any file refuses"
kept "a file"
[[ ! -e "$S/check.json" ]] && ok "a refused proof leaves no check pod" || bad "the check pod stays after a refusal"
rm "$S/store/jetstream/left"; echo '{}' >"$S/check.json" # one that a lost connection left behind
run -- workload
want 0 "" "a platform step after a refused proof passes, also with a leftover check pod"
run -- volume --delete
want 0 "deleted the namespace nats" "... and so does a second try, once the store is empty"
if [[ "$(id -u)" != 0 ]]; then
  cluster unreadable removed
  mkdir -p "$S/store/jetstream/secret/streams/x"; chmod 0 "$S/store/jetstream/secret"
  run -- volume --delete
  want 1 "is not complete" "a folder that the check cannot read proves nothing"
  kept "an unreadable folder"
fi
cluster cut removed
run FAKE_LOG_LINES=2 -- volume --delete
want 1 "is not complete" "a cut log proves nothing"
kept "a cut log"
cluster failedpod removed
run FAKE_PHASE=Failed -- volume --delete
want 1 "is not complete (phase Failed)" "a check pod that failed proves nothing"
kept "a failed check pod"
cluster checkends removed
run FAKE_CHECK_ENDS=1 -- volume --delete
want 1 "ended before the namespace was closed" "a check pod that gave up its place early proves nothing: another pod could have come and gone"
kept "a check pod that ended"
cluster twoclaims removed
echo '{"items":[{"metadata":{"name":"a","uid":"1"}},{"metadata":{"name":"b","uid":"2"}}]}' >"$S/pvc.json"
run -- volume --delete
want 1 "more than one volume claim" "more claims than NATS had are left to a person"
kept "two claims"
cluster running installed
run -- volume --delete
want 1 "a helm release is still in nats" "the volume of a running NATS is refused"
kept "a running NATS"
cluster poddy removed
run FAKE_POD_COMES=1 -- volume --delete
want 1 "are still in nats (pods/other)" "a pod that came during the check stops the delete"
kept "a new pod"
cluster atclose removed
run FAKE_POD_AT_CLOSE=1 -- volume --delete
want 1 "are still in nats (pods/late)" "a pod that came right before the namespace closed stops the delete"
kept "a pod before the close"
cluster quotalate removed
run FAKE_QUOTA_LATE=1 -- volume --delete
want 1 "does not come into force" "a quota that the API server does not apply stops the delete"
kept "a quota without force"
cluster controller removed
echo "statefulsets.apps nats" >"$S/controllers"
run -- volume --delete
want 1 "are still in nats (statefulsets.apps/statefulsets.apps nats)" "a controller without a pod is a workload too"
kept "a controller"
run -- workload
want 1 "are still in nats" "... also for the platform step"
for e in releases pods pvc; do
  cluster "empty-$e" removed
  run FAKE_EMPTY="$e" -- volume --delete
  want 1 "the answer is not a list" "an empty answer for the $e is not taken for none"
  kept "an empty answer for the $e"
done
cluster newclaim removed
run FAKE_NEW_CLAIM=1 -- volume --delete
want 1 "changed during the check" "another claim than the proven one is not deleted"
kept "a changed claim"
for f in "get pvc" "get namespace" "get pods" "get jobs.batch" "helm list" "logs nats-volume-check"; do
  cluster "fail-${f// /-}" removed
  run FAKE_FAIL="$f" -- volume --delete
  want 1 "cannot read" "a failed '$f' stops the step"
  kept "a failed '$f'"
done
cluster usage removed
run -- volume --yes
want 64 "usage" "another argument is a usage error"
kept "a usage error"

[[ $failed == 0 ]] && echo "nats-remove: all passed"
exit "$failed"
