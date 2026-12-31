#!/usr/bin/env bash
# Renders the machine config of every staging node with the pinned Talos provider and the real
# data source of tofu/cluster/talos.tf (local values only: documentation addresses, throwaway
# secrets), then runs `talosctl validate --mode cloud --strict` on each. Needs tofu, talosctl
# and jq (the tools image or CI after setup.sh tofu talosctl). Creates no cloud resource: the
# temporary root has only the talos provider and local state, in a temp folder that is removed
# on exit. Never prints a rendered config (it holds the throwaway cluster secrets).
#
#   bash deploy/staging/tests/talos-validate.sh
set -euo pipefail
STG="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=../versions.env
. "$STG/versions.env"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
provider="$(sed -n '/siderolabs\/talos"/{n;s/.*version *= *"\([^"]*\)".*/\1/p;}' "$STG/tofu/cluster/versions.tf")"
[[ -n "$provider" ]] || { echo "no talos provider version in tofu/cluster/versions.tf" >&2; exit 1; }

PULL_TEST=talosvalidatepullpasswordtestvalue0001
cat >"$T/main.tf" <<TF
terraform {
  required_providers {
    talos = { source = "siderolabs/talos", version = "$provider" }
  }
}
variable "talos_version" { default = "$TALOS_VERSION" }
variable "kubernetes_version" { default = "$KUBERNETES_VERSION" }
variable "talos_installer_image" { default = "$TALOS_INSTALLER_IMAGE" }
# A test value of the registry pull password (card I6-13), letters and digits as secrets-init.sh
# makes them; the rendered config must hold it once, as the RegistryAuthConfig password.
variable "registry_pull_password" {
  default   = "$PULL_TEST"
  sensitive = true
}
# The data cluster's volume (card DATA-STG), as with DATA_CLUSTER=on.
variable "data_volume_gb" { default = 20 }
variable "data_node" { default = "$DATA_NODE" }
locals {
  path_module      = "$STG/tofu/cluster"
  nodes            = { for i in range($NODE_COUNT) : "stg-\${i + 1}" => { private_ip = "10.20.1.\${11 + i}" } }
  public_v4        = { for i in range($NODE_COUNT) : "stg-\${i + 1}" => "203.0.113.\${1 + i}" }
  cluster_name     = "ruum-staging"
  cluster_endpoint = "https://10.20.1.11:6443"
}
resource "talos_machine_secrets" "this" { talos_version = var.talos_version }
output "mc" {
  value     = { for k, v in data.talos_machine_configuration.node : k => v.machine_configuration }
  sensitive = true
}
TF
# The data source exactly as in talos.tf, with path.module pointing at the real root.
sed -n '/^data "talos_machine_configuration" "node"/,/^}/p' "$STG/tofu/cluster/talos.tf" |
  sed 's/\${path.module}/${local.path_module}/g' >>"$T/main.tf"
grep -q 'data "talos_machine_configuration"' "$T/main.tf" || { echo "no talos_machine_configuration in talos.tf" >&2; exit 1; }

cd "$T"
tofu init -input=false -no-color >init.log 2>&1 || { cat init.log >&2; exit 1; }
tofu apply -auto-approve -input=false -no-color >apply.log 2>&1 || { grep -E '^(Error|│ Error)' -A5 apply.log >&2; exit 1; }
tofu output -json mc >mc.json

failed=0
for n in $(jq -r 'keys[]' mc.json); do
  jq -r --arg n "$n" '.[$n]' mc.json >"$n.yaml"
  if talosctl validate --mode cloud --strict --config "$n.yaml" >"$n.log" 2>&1; then
    echo "ok   $n: talosctl validate --mode cloud"
  else
    echo "FAIL $n: talosctl validate --mode cloud"; sed 's/^/     /' "$n.log"; failed=1
  fi
  # The settings of the plan reviews, in the v1.14 documents (checked without printing them).
  need() { grep -qE "$1" "$n.yaml" && echo "ok   $n: $2" || { echo "FAIL $n: $2"; failed=1; }; }
  never() { grep -qE "$1" "$n.yaml" && { echo "FAIL $n: $2"; failed=1; } || echo "ok   $n: $2"; }
  need '^kind: DiscoveryServiceConfig$' "cluster discovery on"
  need '^kind: KubePrismConfig$' "KubePrism on"
  need '^        enforce: restricted$' "Pod Security enforces restricted"
  need "^hostname: $n\$" "static hostname $n"
  need '^kind: UnattendedInstallConfig$' "install document"
  need '^ *- --iface-can-reach=10\.20\.0\.1$' "Flannel VXLAN on the private network"
  # The requests of flannel and kube-proxy (card CAPACITY): Talos's own 100m would take the room of a build.
  for k in KubeFlannelCNIConfig:10m KubeProxyConfig:20m; do
    got="$(awk -v k="kind: ${k%:*}" '/^---$/ { if (f) exit; d = ""; next } { d = d $0 "\n" } $0 == k { f = 1 } END { if (f) printf "%s", d }' "$n.yaml" |
      sed -nE 's/^ +cpu: "?([0-9]+m)"?$/\1/p')"
    [[ "$got" == "${k#*:}" ]] && echo "ok   $n: ${k%:*} asks for ${k#*:} CPU" ||
      { echo "FAIL $n: ${k%:*} asks for '$got' CPU, not ${k#*:}"; failed=1; }
  done
  # local-path-provisioner's host path (talos/patches/local-path-volume.yaml): a user volume on
  # the system disk, and a capped EPHEMERAL so that the disk has room for it.
  # doc KIND NAME: the rendered document of that kind and name (documents split at "---").
  doc() {
    awk -v k="kind: $1" -v nm="name: $2" '
      function out() { if (hk && hn) printf "%s", d; d = ""; hk = hn = 0 }
      /^---$/ { out(); next }
      { d = d $0 "\n"; if ($0 == k) hk = 1; if ($0 == nm) hn = 1 }
      END { out() }' "$n.yaml"
  }
  # The kubelet's PID limit of every pod (backlog I6-19), in the KubeletConfig document.
  kubelet="$(awk '/^---$/ { if (k) exit; d = ""; next } { d = d $0 "\n" } $0 == "kind: KubeletConfig" { k = 1 } END { if (k) printf "%s", d }' "$n.yaml")"
  grep -qE '^ +podPidsLimit: 4096$' <<<"$kubelet" &&
    echo "ok   $n: the kubelet limits every pod to 4096 PIDs (I6-19)" ||
    { echo "FAIL $n: the kubelet limits every pod to 4096 PIDs (I6-19)"; failed=1; }
  # The clean-up of old images must start well before the kubelet evicts pods (15 % of /var free, so
  # 85 % used), and must free a real part of the disk (backlog O-85, card OPS-12).
  high="$(sed -nE 's/^ +imageGCHighThresholdPercent: ([0-9]+)$/\1/p' <<<"$kubelet")"
  low="$(sed -nE 's/^ +imageGCLowThresholdPercent: ([0-9]+)$/\1/p' <<<"$kubelet")"
  [[ "$high" =~ ^[0-9]{2}$ && "$low" =~ ^[0-9]{2}$ ]] && ((high <= 80 && low >= 50 && low + 5 <= high)) &&
    echo "ok   $n: the kubelet removes unused images above $high % of /var, down to $low % (O-85)" ||
    { echo "FAIL $n: the kubelet removes unused images well before it evicts pods (thresholds '$high' and '$low', O-85)"; failed=1; }
  doc UserVolumeConfig local-path | grep -qE '^ +match: system_disk$' &&
    echo "ok   $n: user volume local-path on the system disk" ||
    { echo "FAIL $n: user volume local-path on the system disk"; failed=1; }
  # The disk of the data cluster (card DATA-STG): on its node only, and never the system disk.
  vol="$(doc UserVolumeConfig ruum-data)"
  if [[ "$n" == "$DATA_NODE" ]]; then
    grep -qE '^ +match: .*!system_disk && disk\.model == "+Volume' <<<"$(tr -d "'\\\\" <<<"$vol")" &&
      echo "ok   $n: user volume ruum-data on the attached Hetzner volume" ||
      { echo "FAIL $n: user volume ruum-data on the attached Hetzner volume"; failed=1; }
  elif [[ -z "$vol" ]]; then echo "ok   $n: no volume of the data cluster"
  else echo "FAIL $n: a volume of the data cluster on another node"; failed=1; fi
  doc VolumeConfig EPHEMERAL | grep -qE '^ +maxSize: [0-9]+GiB$' &&
    echo "ok   $n: EPHEMERAL has a maximum size (room for the user volume)" ||
    { echo "FAIL $n: EPHEMERAL has a maximum size (room for the user volume)"; failed=1; }
  grep -q '"paths":\["/var/mnt/local-path"\]' "$STG/k8s/manifests/local-path-storage.yaml" &&
    echo "ok   $n: local-path-provisioner uses /var/mnt/local-path" ||
    { echo "FAIL $n: local-path-provisioner uses /var/mnt/local-path"; failed=1; }
  # The containerd mirror of the cluster registry (card I6-13, talos/registry-mirror.yaml.tmpl).
  doc RegistryMirrorConfig registry.ruum.internal:5000 | grep -qE '^ +- url: http://10\.96\.0\.50:5000$' &&
    echo "ok   $n: registry.ruum.internal:5000 is mirrored to the registry Service 10.96.0.50:5000" ||
    { echo "FAIL $n: registry.ruum.internal:5000 is mirrored to the registry Service 10.96.0.50:5000"; failed=1; }
  auth="$(doc RegistryAuthConfig 10.96.0.50:5000)"
  grep -qx 'username: ruum-pull' <<<"$auth" && grep -qxE "password: \"?$PULL_TEST\"?" <<<"$auth" &&
    echo "ok   $n: the mirror logs in as ruum-pull with the pull password" ||
    { echo "FAIL $n: the mirror logs in as ruum-pull with the pull password"; failed=1; }
  [[ "$(grep -c "$PULL_TEST" "$n.yaml")" == 1 ]] && ! grep -q '__PULL_PASSWORD__' "$n.yaml" &&
    echo "ok   $n: the pull password is in the config once and the placeholder is gone" ||
    { echo "FAIL $n: the pull password is in the config once and the placeholder is gone"; failed=1; }
  never 'node-role.kubernetes.io/control-plane: NoSchedule' "workloads may run on the control plane nodes"
  never '^    (kubelet|install|network):' "no v1alpha1 machine.kubelet/install/network"
  never '^    (apiServer|network|discovery|allowSchedulingOnControlPlanes):' "no v1alpha1 cluster.apiServer/network/discovery"
done
exit "$failed"
