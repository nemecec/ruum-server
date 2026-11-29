#!/usr/bin/env bash
# Prints one line "<node name> <InternalIP>" per node of the cluster (kubectl), for the probes
# that must cover every node (ops/netpol-probe.sh: the registry paths). Fails closed (exit 1, a
# reason on stderr, nothing on stdout) when the nodes cannot be read, the list is empty, or a
# node has no or more than one IPv4 InternalIP: a probe must never skip a node silently.
set -uo pipefail
if ! json="$(kubectl get nodes -o json 2>&1)"; then
  echo "node-snapshot: cannot read the nodes: $json" >&2
  exit 1
fi
if ! lines="$(jq -re '
  if (.items | type) != "array" or (.items | length) == 0 then error("no nodes") else . end
  | .items[]
  | .metadata.name as $n
  | [.status.addresses[]? | select(.type == "InternalIP") | .address
     | select(test("^(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])(\\.(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])){3}$"))] as $ips
  | if ($n | type) != "string" or ($n | test("^[a-z0-9.-]+$") | not) then error("a node with an odd name")
    elif ($ips | length) != 1 then error("node \($n) has \($ips | length) IPv4 InternalIPs, not one")
    else "\($n) \($ips[0])" end' <<<"$json" 2>&1)"; then
  echo "node-snapshot: $lines" >&2
  exit 1
fi
printf '%s\n' "$lines"
