#!/usr/bin/env bash
# Sizing rule (review 2 U-2): when a node is away, what must run elsewhere has to fit on the others, or a
# node upgrade (or a lost node) leaves pods Pending and the drain hangs. For each node in turn: the
# memory requests of all pods, without those of the pods that stay with the node (its DaemonSet and
# static pods, and the pods whose data is on its disk: they wait for it), against the allocatable memory
# of the other nodes. Exit 1 when one does not fit. On the Mac:
#   deploy/staging/tool.sh bash deploy/staging/ops/check-capacity.sh
# Also a NOTE for each of coredns, kube-flannel and kube-proxy that asks for more than 20m CPU: Talos's own
# 100m is back, and a build may find no room (card CAPACITY, README "Room for a build", the hand steps).
# Before card DATA-STG the pods that stay counted too, so the check refused what fits.
set -euo pipefail
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export KUBECONFIG="${KUBECONFIG:-$WORK/kubeconfig}"
nodes="$(kubectl get nodes -o json)"
pods="$(kubectl get pods -A -o json)"
# Files, not arguments: the list of the pods is longer than an argument may be.
out="$(jq -rn --slurpfile nn <(printf '%s' "$nodes") --slurpfile pp <(printf '%s' "$pods") '
  def mi: if . == null then 0 else
      (capture("^(?<n>[0-9.]+)(?<u>[A-Za-z]*)$") // error("odd quantity \(.)")) as $q | ($q.n | tonumber)
      * ({"": 1, "Ki": 1024, "Mi": 1048576, "Gi": 1073741824, "k": 1000, "M": 1000000, "G": 1000000000}[$q.u] // error("odd unit \($q.u)")) / 1048576 end;
  def m: if . == null then 0 else tostring | if endswith("m") then .[:-1] | tonumber else tonumber * 1000 end end;
  $nn[0] as $nodes | $pp[0] as $pods
  | [$nodes.items[] | {name: .metadata.name, alloc: (.status.allocatable.memory | mi)}] as $n
  | [$pods.items[] | select(.status.phase != "Succeeded" and .status.phase != "Failed") | {
      node: .spec.nodeName,
      req: (([.spec.containers[].resources.requests.memory | mi] | add // 0) + (.spec.overhead.memory | mi)),
      stays: (any(.metadata.ownerReferences[]?; .kind == "DaemonSet" or .kind == "Node") or any(.spec.volumes[]?; .persistentVolumeClaim != null)) }] as $p
  | if ($n | length) < 2 then error("fewer than 2 nodes") else . end
  | ($p | map(.req) | add // 0) as $all
  | [$n[] | .name as $gone | {gone: $gone, need: ($all - ([$p[] | select(.node == $gone and .stays) | .req] | add // 0)), fit: ([$n[] | select(.name != $gone) | .alloc] | add)}] as $r
  | "memory requests of all pods: \($all | ceil) MiB",
    ($r[] | "without \(.gone): \(.need | ceil) MiB to place, \(.fit | floor) MiB on the other nodes" + (if .need > .fit then "  DOES NOT FIT" else "" end)),
    (if any($r[]; .need > .fit) then "check-capacity: requests do not fit when a node is away; add stg-4 before the next upgrade" else empty end),
    ([$pods.items[] | select(.metadata.namespace == "kube-system")
      | ((.metadata.name // "") | capture("^(?<n>coredns|kube-flannel|kube-proxy)-").n) as $w
      | {w: $w, cpu: ([.spec.containers[].resources.requests.cpu | m] | add // 0)} | select(.cpu > 20)]
      | group_by(.w)[] | "NOTE \(.[0].w) asks for \(map(.cpu) | max)m CPU, not at most 20m: a build may find no room (README, Room for a build)")
')"
printf '%s\n' "$out"
[[ "$out" != *"DOES NOT FIT"* ]]
