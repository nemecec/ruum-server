# The node sources of the cluster registry (registry-clients in charts/platform registry.yaml):
# one /32 per node, the network address of the node's pod range (spec.podCIDR). A node's
# containerd that pulls from the registry Service across nodes reaches the registry pod over
# flannel's VXLAN, and the kernel gives that traffic the address of the node's flannel.1
# interface: the network address of its pod range (on staging stg-2 flannel.1 is 10.244.2.0/32,
# podCIDR 10.244.2.0/24; checked with `talosctl get addresses`). Pods never get that address
# (cni0 has .1, pods .2 and up), so no pod is let in; the whole pod range never is.
#
#   kubectl get nodes -o json | jq -ce -f registry-node-sources.jq
#
# Fails (jq error, exit 5) for a node without a pod range, a range that is not an IPv4 /24 with a
# .0 address (the network address; Talos gives every node a /24 of 10.244.0.0/16), or no node.
[ .items[]
  | (.spec.podCIDR // error("node \(.metadata.name) has no spec.podCIDR"))
  | if test("^(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\\.(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\\.(25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\\.0/24$")
    then (split("/")[0] + "/32")
    else error("unexpected spec.podCIDR \(.)") end ]
| unique
| if length == 0 then error("no node has a pod range") else . end
