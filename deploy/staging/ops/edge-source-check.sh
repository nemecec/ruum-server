#!/usr/bin/env bash
# Who connects to the edge (card CTRLSAFE). The network policy of the edge and Caddy's proxy protocol
# list name one address, the private one of the load balancer (loadBalancerIP of charts/platform). This
# check reads on every node which addresses really connect to the NodePorts of the edge (the table of
# connections of the kernel, /proc/net/nf_conntrack). Read-only. In the tools container with the admin
# files:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/edge-source-check.sh [--address <IPv4>]
#
#   --address   the address that is expected (default: loadBalancerIP of charts/platform/values.yaml)
#
# On each node:
# - every connection to a NodePort of the edge comes from that address (FAIL names any other one);
# - on ports 443 and 80 a short connection from it was answered in the last two minutes: the health
#   checks of the load balancer come every 10 seconds. A connection that the network policy drops never
#   gets into the table. So run it before a change of the address, and again three minutes after it.
# It counts the connections to the private address of the node only (its InternalIP). A connection to another
# address of the node is not in the list; the network policy has the same rule for it.
#
# Exit 0: as expected. Exit 1: another address, or no answered connection. Exit 2: a node could not be read.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TRIES="${EDGE_SOURCE_TRIES:-6}"
PAUSE="${EDGE_SOURCE_PAUSE:-5}"
# NodePorts of charts/ruum edge.yaml: HTTPS, HTTP, and HTTP of the release before backlog O-53.
HTTPS=30443 HTTP=30081 OLD_HTTP=30080
cannot() { echo "edge-source-check: $*" >&2; exit 2; }

want="$(awk '$1 == "loadBalancerIP:" { print $2 }' "$HERE/../charts/platform/values.yaml")"
if [[ "${1:-}" == --address && $# == 2 ]]; then want="$2"; shift 2; fi
[[ $# == 0 ]] || cannot "usage: edge-source-check.sh [--address <IPv4>]"
[[ "$want" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || cannot "no IPv4 address to expect (got '$want')"
for t in kubectl talosctl jq; do command -v "$t" >/dev/null || cannot "$t is missing"; done

nodes="$(kubectl get nodes -o json | jq -r '.items[] | "\(.metadata.name) \([.status.addresses[] | select(.type == "InternalIP") | .address] | first)"')" &&
  [[ -n "$nodes" ]] || cannot "cannot list the nodes"

# connections <node address>: "<source> <port> <answered|open|unanswered>" for each connection to a NodePort of the
# edge. "answered" is one that has ended: the kernel forgets it after two minutes, so it is a new one.
connections() {
  local table
  table="$(talosctl -n "$1" read /proc/net/nf_conntrack </dev/null 2>/dev/null)" && [[ -n "$table" ]] || return 1
  awk -v node="$1" -v ports=" $HTTPS $HTTP $OLD_HTTP " '$3 == "tcp" {
    src = dst = port = ""
    for (i = 1; i <= NF; i++) {
      if (src == "" && $i ~ /^src=/) src = substr($i, 5)
      else if (dst == "" && $i ~ /^dst=/) dst = substr($i, 5)
      else if (port == "" && $i ~ /^dport=/) port = substr($i, 7)
    }
    if (dst != node || index(ports, " " port " ") == 0) next
    print src, port, (/\[UNREPLIED\]/ ? "unanswered" : ($6 == "TIME_WAIT" || $6 == "CLOSE") ? "answered" : "open")
  }' <<<"$table"
}

failed=0
while read -r name address <&3; do
  others="" https=0 http=0 total=0
  for ((try = 1; try <= TRIES; try++)); do
    seen="$(connections "$address")" || cannot "cannot read the connections of node $name ($address)"
    total=$((total + $(grep -c . <<<"$seen")))
    others+="$(awk -v want="$want" 'NF && $1 != want { print $1 }' <<<"$seen")"$'\n'
    grep -qxF "$want $HTTPS answered" <<<"$seen" && https=1
    grep -qxF "$want $HTTP answered" <<<"$seen" && http=1
    [[ $https$http == 11 ]] && break
    ((try < TRIES)) && sleep "$PAUSE"
  done
  others="$(sort -u <<<"$others" | grep . | head -n 5 | paste -sd ' ' -)"
  if [[ -n "$others" ]]; then
    echo "FAIL $name: connections to the edge from $others, not only from $want"; failed=1
  elif [[ $https$http != 11 ]]; then
    echo "FAIL $name: no answered connection from $want in the last minutes ($([[ $https == 1 ]] || echo "HTTPS, NodePort $HTTPS; ")$([[ $http == 1 ]] || echo "HTTP, NodePort $HTTP"))"; failed=1
  else
    echo "PASS $name: every connection to the edge comes from $want ($total seen), and it gets answers on HTTPS and HTTP"
  fi
done 3<<<"$nodes"
exit "$failed"
