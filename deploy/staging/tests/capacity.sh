#!/usr/bin/env bash
# Card CAPACITY: with four awake apps, one build fits on at least one server, also while a release rolls
# out (README "Room for a build"). Renders both charts, reads the requests of the other releases
# (k8s/values), of the network policy agent and of Talos (talos/patches), and adds them up in capacity.py.
# Offline: it asks no cluster. Needs python3, jq and helm (or docker: helm of the tools image).
#
#   deploy/staging/tests/capacity.sh
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
ROOT="$(cd "$STG/../.." && pwd)"
# shellcheck source=../versions.env
. "$STG/versions.env"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

if ! command -v helm >/dev/null; then
  img=""
  if command -v docker >/dev/null && docker info >/dev/null 2>&1; then img="$(bash "$STG/tools-image.sh" ensure 2>/dev/null)" || img=""; fi
  if [[ -z "$img" ]]; then
    [[ -z "${CI:-}" ]] || { bad "no helm: the room for a build is not checked"; exit 1; }
    echo "== room for a build: skipped (no helm, no docker)"; exit 0
  fi
  helm() { docker run --rm -i --user "$(id -u):$(id -g)" --cap-drop ALL --tmpfs /tmp:rw,exec -e HOME=/tmp -v "$ROOT:$ROOT:ro" -w "$ROOT" "$img" helm "$@"; }
fi
command -v python3 >/dev/null || { bad "no python3: the room for a build is not checked"; exit 1; }

# to_json: the YAML documents of stdin as one JSON list (helm reads the YAML).
to_json() { jq -Rs '{text: .}' | helm template x "$HERE/fixtures/to-json" -f - | sed -n '/^{"docs":/p' | jq -ce '.docs'; }
sha() { printf 'sha256:%064d' "$1"; }
R=ghcr.io/nemecec
ruum() {
  helm template ruum "$STG/charts/ruum" --set "images.server=$R/ruum-server@$(sha 0)" --set "images.edge=$R/ruum-edge@$(sha 1)" \
    --set "images.gateway=$R/ruum-gateway@$(sha 3)" --set "images.egress=$R/ruum-egress@$(sha 4)" \
    --set "images.runtimeApi=$R/ruum-gateway@$(sha 3)" --set "runtime.supervisorImage=$R/ruum-supervisor@$(sha 5)" </dev/null
}
platform() {
  local dc=()
  [[ "$DATA_CLUSTER" != on ]] || dc=(--set dataCluster.enabled=true --set "dataCluster.node=$DATA_NODE" --set "dataCluster.image=$R/ruum-postgres-data@$(sha 9)" --set "dataCluster.pooler.image=$POOLER_IMAGE")
  helm template platform "$STG/charts/platform" --set 'registry.nodeSources={10.244.1.0/32,10.244.2.0/32}' --set generation=202611111200 \
    --set "deployController.image=$R/ruum-deploy-controller@$(sha 2)" --set-string deployController.commit=0123456789abcdef0123456789abcdef01234567 \
    ${dc[@]+"${dc[@]}"} </dev/null
}
# The charts of others are not in this repository. Their pods' requests are in our values.
values() { to_json <"$STG/k8s/values/$1.yaml" | jq -ce '.[0]'; }
need() { [[ -s "$1" ]] || { bad "cannot read $2"; exit 1; }; }

ruum >"$TMP/ruum.yaml" && to_json <"$TMP/ruum.yaml" >"$TMP/ruum.json"; need "$TMP/ruum.json" charts/ruum
platform >"$TMP/platform.yaml" && to_json <"$TMP/platform.yaml" >"$TMP/platform.json"; need "$TMP/platform.json" charts/platform
for v in cert-manager cnpg barman-cloud zitadel; do values "$v" >"$TMP/$v.json"; need "$TMP/$v.json" "k8s/values/$v.yaml"; done
to_json <"$STG/k8s/manifests/kube-network-policies.yaml" >"$TMP/netpol.json"; need "$TMP/netpol.json" kube-network-policies.yaml
to_json <"$STG/talos/patches/cluster.yaml" >"$TMP/talos.json"; need "$TMP/talos.json" talos/patches/cluster.yaml
to_json <"$STG/k8s/manifests/runtimeclass.yaml" >"$TMP/class.json"; need "$TMP/class.json" runtimeclass.yaml

# Fixed numbers, read on staging on 2026-12-31 (Talos v1.14.5, Kubernetes v1.37.2):
# - what a cx23 has for pods (kubectl get nodes, .status.allocatable);
# - the pods that Talos makes and that no file here sizes; coredns has the 20m of the hand step in the README
#   (Talos has no setting for it and asks for 100m again after every ops/upgrade-k8s.sh);
# - an app without a size of its own: 250m and 256Mi (crates/ruum-runtime), plus the runtime class.
jq -n --argjson servers "$NODE_COUNT" \
  --slurpfile ruum "$TMP/ruum.json" --slurpfile platform "$TMP/platform.json" --slurpfile cm "$TMP/cert-manager.json" \
  --slurpfile cnpg "$TMP/cnpg.json" --slurpfile barman "$TMP/barman-cloud.json" --slurpfile zitadel "$TMP/zitadel.json" \
  --slurpfile netpol "$TMP/netpol.json" --slurpfile talos "$TMP/talos.json" --slurpfile class "$TMP/class.json" '
  def talos($kind): [$talos[0][] | select(.kind == $kind) | .resources.requests] | if length == 1 and .[0].cpu and .[0].memory then .[0] else error("no requests of \($kind)") end;
  def dep($v; $strategy): {kind: "Deployment", spec: {replicas: ($v.replicaCount // 1), strategy: $strategy, template: {spec: {containers: [{resources: ($v.resources // error("no resources"))}]}}}};
  def env($n): [$ruum[0][] | select(.kind == "Deployment" and .metadata.name == "ruum-server") | .spec.template.spec.containers[].env[] | select(.name == $n) | .value] | if length == 1 then .[0] | tonumber else error("no \($n)") end;
  ([$class[0][] | select(.kind == "RuntimeClass")][0].overhead.podFixed) as $over
  | {servers: $servers, apps: 4, node: {cpu: "1950m", memory: "3267120Ki"},
     app: {cpu: "\(250 + ($over.cpu | rtrimstr("m") | tonumber))m", memory: "\(256 + ($over.memory | rtrimstr("Mi") | tonumber))Mi"},
     build: {cpu: "\(env("RUUM_BUILD_CPU_MILLIS") + ($over.cpu | rtrimstr("m") | tonumber))m", memory: "\(env("RUUM_BUILD_MEMORY_MIB") + ($over.memory | rtrimstr("Mi") | tonumber))Mi"},
     system_every: [{cpu: "200m", memory: "512Mi"}, {cpu: "50m", memory: "256Mi"}, {cpu: "10m", memory: "64Mi"}, talos("KubeFlannelCNIConfig"), talos("KubeProxyConfig")],
     system_free: [{cpu: "20m", memory: "70Mi"}, {cpu: "20m", memory: "70Mi"}],
     releases: {
       "charts/ruum": $ruum[0], "charts/platform": $platform[0],
       "zitadel": [dep($zitadel[0]; null)],
       "cert-manager": [dep($cm[0]; null), dep($cm[0].webhook; null), dep($cm[0].cainjector; null)],
       "cnpg": [dep($cnpg[0]; null)], "barman-cloud": [dep($barman[0]; {type: "Recreate"})],
       "kube-network-policies": $netpol[0]}}' >"$TMP/in.json" || { bad "the requests of the staging pods cannot be read"; exit 1; }

if python3 "$HERE/capacity.py" "$TMP/in.json"; then ok "one build fits next to four awake apps"
else bad "a build may find no room next to four awake apps: README \"Room for a build\""; fi

# The check itself: each of these takes the room away, and it must say so.
refuses() { # refuses WHAT JQ-EDIT
  jq "$2" "$TMP/in.json" >"$TMP/worse.json" || { bad "the edit of: $1"; return; }
  ! cmp -s <(jq -S . "$TMP/in.json") <(jq -S . "$TMP/worse.json") || { bad "the edit changes nothing: $1"; return; }
  local out rc=0
  out="$(python3 "$HERE/capacity.py" "$TMP/worse.json" 2>&1)" || rc=$?
  if [[ $rc == 1 && "$out" == *"A BUILD MAY NOT FIT"* ]]; then ok "refused: $1"; else bad "not refused (exit $rc): $1"; fi
}
refuses "100m for flannel and for kube-proxy again" '(.system_every[-2:][] | .cpu) = "100m"'
refuses "a fifth awake app" '.apps = 5'
refuses "the memory of ruum-server of before (200Mi)" '(.releases["charts/ruum"][] | select(.kind == "Deployment" and .metadata.name == "ruum-server") | .spec.template.spec.containers[].resources.requests.memory) = "200Mi"'
refuses "one server less" '.servers = 2'
refuses "a second replica of Zitadel" '.releases.zitadel[0].spec.replicas = 2'
exit "$failed"
