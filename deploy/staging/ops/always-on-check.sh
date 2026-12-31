#!/usr/bin/env bash
# The staging check of always-on apps (card LR-5b): an always-on app comes back on another server by
# itself, before any visitor. A person starts it, in the tools container with the admin kubeconfig. No
# other script calls it.
#
#   deploy/staging/tool.sh bash deploy/staging/ops/always-on-check.sh --app <uuid> --host <app host> [--body <text>]
#     looks only, and changes nothing: the setting, the app's one pod, its node, and what else is there
#   ... --move <node> [--node-has-data]
#     moves this app away from its node
#   ... --watch-lost <node>
#     changes nothing: waits until the app runs on another node, while you switch <node> off
#
#   --app            the ID of a public node22 test app whose live version has resources.min_instances: 1
#   --host           its live host (without a scheme)
#   --body           a text that its page must hold
#   --node-has-data  you read the list of the databases and other pods with a disk on <node>, and
#                    go on. They stay where they are.
#
# Before: a release with card LR-5b runs, and RUUM_APPS_ALWAYS_ON is `on` in the Deployment ruum-server.
#
# --move: <node> must be the node of the app (you type it, so you know which one it is).
#   1. It prints every pod on the node: what this check moves (the pod of this app and nothing else) and
#      what stays. With a database, or another pod with a disk, on the node it stops, unless you add
#      --node-has-data. A pod with a disk cannot run on another node.
#   2. It takes the node out of scheduling (cordon) and evicts the app's pod (kubectl drain with the
#      selector of this app). No other pod is stopped. While the node is out, a pod that ends there by
#      itself does not come back there: so do not run a deploy or an upgrade at the same time.
#   3. It waits until a new pod of the app is ready on another node, at most RUUM_ALWAYS_ON_WAIT seconds
#      (default 180). It sends no request to the app before that, because a visit would start it too.
#   4. Then the host answers 200, and the app has one pod.
#   5. At the end, also after an error or Ctrl-C, it puts the node back into scheduling.
#   A drain of the whole node is not here: ops/upgrade-talos.sh does that, one node at a time, and moves
#   the primary database first.
#
# A lost server, without harm to live data. Never switch off a node with a database: the platform's
# database, the data cluster and the registry have their data on its disk. Use a node that has none:
#   1. Add a fourth node (NODE_COUNT=4 and `up.sh --apply`; README "Room" has the price). It gets no database.
#   2. Move the app there: `--move` until it is on the new node (it prints the node).
#   3. Run the check without options. It must say that no pod with a disk is on the new node.
#   4. Start `--watch-lost <new node>`. When it says so, switch that server off in the Hetzner console.
#      Kubernetes takes about 5 minutes to give the node up, and the platform one more. So the app is back
#      after about 7 minutes; the watch waits at most RUUM_ALWAYS_ON_LOST_WAIT seconds (default 900).
#   5. Switch the server on again. Then run the check without options: the app has one pod.
#   6. Remove the fourth node again.
#   What it does not show: a node that is only cut off from the network goes on running its old pod for a
#   while, next to the new one (docs/STEP3.md "Always-on apps").
#
# No secret is read or printed. Exit 0: every line is PASS, NOTE or SKIP. Exit 1: a FAIL. Exit 2: bad
# arguments, it stopped before a change, or a cluster read failed. Tests: tests/always-on.sh (offline).
set -uo pipefail
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
NS="${RUUM_APPS_NAMESPACE:-ruum-apps}"
WAIT="${RUUM_ALWAYS_ON_WAIT:-180}"
LOST_WAIT="${RUUM_ALWAYS_ON_LOST_WAIT:-900}"
POLL="${RUUM_ALWAYS_ON_POLL:-5}"

usage() { sed -n '2,20p' "$0" >&2; exit 2; }
app="" host="" body="" mode=look node="" data_ok=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --app) app="${2:-}"; shift 2 || usage ;;
    --host) host="${2:-}"; shift 2 || usage ;;
    --body) body="${2:-}"; shift 2 || usage ;;
    --move | --watch-lost)
      [[ "$mode" == look ]] || usage
      mode="${1#--}" node="${2:-}"; shift 2 || usage ;;
    --node-has-data) data_ok=1; shift ;;
    *) usage ;;
  esac
done
[[ "$app" =~ ^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$ ]] || usage
[[ "$host" =~ ^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$ ]] || usage
[[ "$mode" == look || "$node" =~ ^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$ ]] || usage
for v in WAIT LOST_WAIT POLL; do
  [[ "${!v}" =~ ^[0-9]{1,5}$ ]] || { echo "always-on-check: $v must be a number" >&2; exit 2; }
done

failed=0 cordoned=0
TMP="$(mktemp -d)" || exit 2
pass() { printf 'PASS always-on: %s\n' "$*"; }
note() { printf 'NOTE always-on: %s\n' "$*"; }
fail() { printf 'FAIL always-on: %s\n' "$*"; failed=1; }
stop() { printf 'STOP always-on: %s\n' "$*"; exit 2; }
unread() { stop "$* (a cluster read failed, not a check result: $(kread_err))"; }
# shellcheck disable=SC2329 # called by the trap
at_exit() {
  local rc=$?
  trap - EXIT
  trap '' INT TERM
  if [[ $cordoned == 1 ]]; then
    if knet kubectl uncordon "$node" >"$TMP/uncordon"; then
      echo "the node $node is back in scheduling"
    else
      echo "FAIL always-on: the node $node is still out of scheduling. Run: kubectl uncordon $node"
      rc=1
    fi
  fi
  rm -rf "$TMP"
  kread_cleanup
  exit "$rc"
}
trap at_exit EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

SELECTOR="ruum.managed=ruum-runtime,ruum.app=$app,ruum.env=live"
# app_pods: "<uid> <name> <node> <ready: yes or no>" of each live pod of the app that is not ending.
app_pods() {
  local json
  json="$(kread --nonempty kubectl -n "$NS" get pods -l "$SELECTOR" -o json)" || return 1
  jq -r '.items[] | select(.metadata.deletionTimestamp == null)
    | select(.status.phase != "Succeeded" and .status.phase != "Failed")
    | "\(.metadata.uid) \(.metadata.name) \(.spec.nodeName // "-") \(if any(.status.conditions[]?; .type == "Ready" and .status == "True") then "yes" else "no" end)"' <<<"$json"
}
serves() {
  local code
  code="$(curl -s -o "$TMP/page" -w '%{http_code}' --max-time 20 "https://$host/" 2>/dev/null)" || code=000
  echo "$code" >"$TMP/code"
  [[ "$code" == 200 ]] && { [[ -z "$body" ]] || grep -qF -- "$body" "$TMP/page"; }
}
# elsewhere UID SECONDS: waits for a ready pod of the app that is not UID and not on $node.
elsewhere() {
  local begun=$SECONDS pods uid name on ready
  while :; do
    if pods="$(app_pods)"; then
      while read -r uid name on ready; do
        if [[ -n "$uid" && "$uid" != "$1" && "$on" != "$node" && "$ready" == yes ]]; then
          echo "$name $on $((SECONDS - begun))"
          return 0
        fi
      done <<<"$pods"
    fi
    ((SECONDS - begun < $2)) || return 1
    sleep "$POLL"
  done
}
finish() {
  if [[ $failed == 0 ]]; then echo "always-on-check: all checks passed ($mode)"; exit 0; fi
  echo "always-on-check: FAILED ($mode)"; exit 1
}

# The setting, the app and its node.
server="$(kread --nonempty kubectl -n ruum get deployment ruum-server -o json)" || unread "could not read the Deployment ruum/ruum-server"
setting="$(jq -r '[.spec.template.spec.containers[] | select(.name == "server") | (.env // [])[] | select(.name == "RUUM_APPS_ALWAYS_ON") | .value] | first // "off"' <<<"$server")"
[[ "$setting" == on ]] || { fail "RUUM_APPS_ALWAYS_ON is not on in ruum-server: no app is kept"; finish; }
pass "the setting is on"
pods="$(app_pods)" || unread "could not read the pods of the app"
count="$(grep -c . <<<"$pods")"
[[ "$count" == 1 ]] || { fail "the app has $count live pods, not 1"; finish; }
read -r uid pod on ready <<<"$pods"
[[ "$ready" == yes ]] || { fail "the pod $pod is not ready"; finish; }
pass "the app has one pod, $pod, on the node $on"
[[ "$mode" == look || "$node" == "$on" ]] || stop "the app is on the node $on, not on $node: nothing was changed"

# What is on its node.
kread --nonempty kubectl get pods -A --field-selector "spec.nodeName=$on" -o json >"$TMP/node.json" || unread "could not read the pods of the node $on"
jq -r --arg uid "$uid" '.items[] | select(.status.phase != "Succeeded" and .status.phase != "Failed")
  | "\(if .metadata.uid == $uid then "app"
       elif (.metadata.labels["cnpg.io/cluster"] != null) then "database"
       elif any(.spec.volumes[]?; .persistentVolumeClaim != null) then "disk"
       else "other" end) \(.metadata.namespace)/\(.metadata.name)"' "$TMP/node.json" >"$TMP/on-node" || stop "the pods of the node $on could not be read"
grep -q '^app ' "$TMP/on-node" || stop "the pods of the node $on do not name the app's pod: run it again"
echo "On the node $on:"
sed -n 's/^app /  moves with --move: /p' "$TMP/on-node"
sed -n 's/^database /  stays, a DATABASE with its data on this node: /p; s/^disk /  stays, has a disk on this node: /p' "$TMP/on-node"
sed -n 's/^other /  stays: /p' "$TMP/on-node"
data="$(grep -c '^database \|^disk ' "$TMP/on-node")"
if [[ "$data" == 0 ]]; then
  note "no pod with a disk is on $on: it can be the lost server of --watch-lost"
else
  note "$data pod(s) with a disk are on $on: never switch this server off for a test"
fi

case "$mode" in
  look)
    if serves; then pass "https://$host/ answers 200"; else fail "https://$host/ answers $(cat "$TMP/code"), or without its text"; fi
    finish ;;
  watch-lost)
    [[ "$data" == 0 ]] || stop "$on holds a pod with a disk: do not switch it off"
    echo "Switch the server $on off now. Waiting at most $LOST_WAIT s for the app on another node (no request is sent to it) ..."
    limit="$LOST_WAIT" ;;
  move)
    [[ "$data" == 0 || $data_ok == 1 ]] || stop "$on holds a database or another pod with a disk (above). They would stay, and only the app moves. Add --node-has-data to go on"
    unschedulable="$(kread kubectl get node "$on" -o 'jsonpath={.spec.unschedulable}')" || unread "could not read the node $on"
    [[ -z "${unschedulable//[[:space:]]/}" ]] || stop "the node $on is out of scheduling already: somebody works on it"
    # Set before the call: a call whose answer got lost can have worked.
    cordoned=1
    knet kubectl cordon "$node" >"$TMP/cordon" || stop "could not take $node out of scheduling: $(tail -n 1 "$TMP/cordon")"
    # --force: the pods of apps have no controller. The selector names this app only.
    kubectl drain "$node" --pod-selector "$SELECTOR" --force --ignore-daemonsets --delete-emptydir-data --timeout=120s >"$TMP/drain" 2>&1 ||
      { fail "the eviction of $pod failed: $(tail -n 1 "$TMP/drain")"; finish; }
    pass "$pod was evicted, and no other pod"
    limit="$WAIT" ;;
esac

if back="$(elsewhere "$uid" "$limit")"; then
  read -r new to secs <<<"$back"
  pass "$new is ready on the node $to after $secs s, without a visitor"
else
  fail "no ready pod of the app on another node after $limit s"
  finish
fi
if serves; then pass "https://$host/ answers 200"; else fail "https://$host/ answers $(cat "$TMP/code"), or without its text"; fi
pods="$(app_pods)" || unread "could not read the pods of the app"
count="$(grep -c . <<<"$pods")"
if [[ "$count" == 1 ]]; then pass "the app has one pod"; else fail "the app has $count pods, not 1"; fi
finish
