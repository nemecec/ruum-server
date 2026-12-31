#!/usr/bin/env bash
# The registry of app images against its staging config (card REG-CAP):
#
#   deploy/staging/tests/registry-e2e.sh
#
# Renders charts/platform, starts zot with the rendered config.json and an htpasswd of the three
# users (random test passwords), and runs the e2e test of crates/ruum-runtime `src/images.rs`
# against it: the sweep client passes the conformance suite of ruum_core::runtime::images, the
# sweep check passes (card SWEEP-FIX, ruum_core::apps::image_gc::run_image_sweep_check: on a test
# repository the sweep deletes the unneeded manifest and keeps the needed one, and a recorded
# digest of a repository zot does not have, which zot answers with 400 NAME_UNKNOWN, is no
# error), and the access rules hold (the sweep user cannot see or delete a base image, the push user cannot
# delete or move a tag, no anonymous access). The same zot version as the chart, for the
# machine's architecture (the chart pins the amd64 image of staging's nodes). Needs docker, jq
# and cargo (the build server); helm and htpasswd come from the tools image when not installed. Exit 0 when the test passed. The container is removed at exit.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
ROOT="$(cd "$STG/../.." && pwd)"
TMP="$(mktemp -d)"
name="ruum-registry-e2e-$$"
cleanup() { docker rm -f -v "$name" >/dev/null 2>&1 || true; rm -rf "$TMP"; }
trap cleanup EXIT

image="$(sed -n 's/^  image: \(ghcr.io\/project-zot\/zot-linux-\)amd64:\(v[0-9.]*\)@.*/\1ARCH:\2/p' "$STG/charts/platform/values.yaml")"
[[ -n "$image" ]] || { echo "registry-e2e: no zot image in charts/platform/values.yaml" >&2; exit 2; }
case "$(uname -m)" in
  x86_64 | amd64) arch=amd64 ;;
  aarch64 | arm64) arch=arm64 ;;
  *) echo "registry-e2e: unknown architecture $(uname -m)" >&2; exit 2 ;;
esac
image="${image/ARCH/$arch}"

# helm and htpasswd: from PATH, else from the tools image (as tests/run.sh and k8s/apply.sh).
if ! command -v helm >/dev/null || ! command -v htpasswd >/dev/null; then
  TOOLS_IMG="$(bash "$STG/tools-image.sh" ensure)"
  intools() { docker run --rm -i --user "$(id -u):$(id -g)" --cap-drop ALL --tmpfs /tmp:rw,exec -e HOME=/tmp -v "$ROOT:$ROOT:ro" -w "$ROOT" "$TOOLS_IMG" "$@"; }
  command -v helm >/dev/null || helm() { intools helm "$@"; }
  command -v htpasswd >/dev/null || htpasswd() { intools htpasswd "$@"; }
fi

helm template platform "$STG/charts/platform" --set generation=202611111200 \
  --set "deployController.image=ghcr.io/nemecec/ruum-deploy-controller@sha256:$(printf '%064d' 0)" \
  --set-string "deployController.commit=$(printf '%040d' 0)" \
  --set 'registry.nodeSources={10.244.1.0/32}' --set registry.enabled=true >"$TMP/platform.yaml"
awk '/^# Source: [a-z-]*\/templates\/registry.yaml/ {on=1; next} /^# Source:/ {on=0} on' "$TMP/platform.yaml" |
  sed -n '/^  config.json: |$/,/^---$/p' | sed '1d;$d' | sed 's/^    //' >"$TMP/config.json"
jq -e '.http.accessControl.repositories["ruum/**"]' "$TMP/config.json" >/dev/null

pw() { openssl rand -hex 20; }
pull="$(pw)" push="$(pw)" sweep="$(pw)"
mkdir -p "$TMP/auth"
for u in "ruum-pull:$pull" "ruum-push:$push" "ruum-sweep:$sweep"; do
  printf '%s\n' "${u#*:}" | htpasswd -niB -C 10 "${u%%:*}" | head -1
done >"$TMP/auth/htpasswd"
chmod -R a+rX "$TMP"

docker run -d --name "$name" -p 127.0.0.1::5000 \
  -v "$TMP/config.json:/etc/zot/config.json:ro" -v "$TMP/auth:/etc/zot/auth:ro" \
  --tmpfs /var/lib/registry:uid=10001,gid=10001 --user 10001:10001 \
  "$image" serve /etc/zot/config.json >/dev/null
port="$(docker port "$name" 5000/tcp | head -1 | sed 's/.*://')"
url="http://127.0.0.1:$port"
for _ in $(seq 1 60); do
  code="$(curl -s -o /dev/null -w '%{http_code}' "$url/v2/" || true)"
  [[ "$code" == 401 ]] && break
  sleep 1
done
[[ "${code:-}" == 401 ]] || { docker logs "$name" >&2; echo "registry-e2e: zot did not start" >&2; exit 1; }

cd "$ROOT"
RUUM_IMAGES_E2E_URL="$url" RUUM_IMAGES_E2E_PUSH_PASSWORD="$push" RUUM_IMAGES_E2E_SWEEP_PASSWORD="$sweep" \
  cargo test -p ruum-runtime --lib -- images::tests::a_real_registry --nocapture
echo "registry-e2e: passed"
