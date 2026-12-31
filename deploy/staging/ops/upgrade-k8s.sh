#!/usr/bin/env bash
# Upgrades Kubernetes with `talosctl upgrade-k8s` (review 2 U-1), after upgrade-talos.sh. Change
# KUBERNETES_VERSION in versions.env in a pull request first. talosctl upgrades the control plane
# components and the kubelets node by node and checks each step. On the Mac:
#   deploy/staging/tool.sh bash deploy/staging/ops/upgrade-k8s.sh
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=../versions.env
. "$HERE/../versions.env"
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export TALOSCONFIG="$WORK/talosconfig" KUBECONFIG="$WORK/kubeconfig"
bash "$HERE/check-capacity.sh"
# The first node of the talosconfig: a private address (the endpoints are the admin tunnel).
first="$(talosctl config info -o json | jq -r '.nodes[0]')"
talosctl -n "$first" upgrade-k8s --to "${KUBERNETES_VERSION#v}"
# The upgrade puts Talos's own requests of coredns back (100m CPU, no setting for it). Ours: README "Room for a build".
kubectl -n kube-system set resources deployment/coredns --requests="$COREDNS_REQUESTS"
kubectl -n kube-system rollout status deployment/coredns --timeout=5m
kubectl -n data wait --for=condition=Ready cluster/pg --timeout=15m >/dev/null
echo "Kubernetes is at $KUBERNETES_VERSION"
