#!/usr/bin/env bash
# Live checks of the build pods' namespace (card I6-13), as the admin through the admin tunnel:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/build-check.sh
#
# Server-side dry runs only (nothing is made): a pod in the shape of the Kubernetes builder's
# build pod (crates/ruum-runtime src/builder/kube.rs pod_body) passes the admission rules of
# ruum-builds (k8s/manifests/builds-admission.yaml), and each variant that breaks a rule is
# refused: no gVisor, a token, another account, a Secret volume, an init container, an image that
# is not the node22 base by digest from the cluster registry, a value from a Secret; and a Secret
# in ruum-builds is refused. Prints PASS or FAIL per line; exit 1 on a FAIL. Only a rule's own
# refusal counts as "refused": a variant that failed for another reason (no answer of the API, no right to
# ask) was not checked, and that is a FAIL too.
set -uo pipefail
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
trap kread_cleanup EXIT
NS=ruum-builds
IMAGE="registry.ruum.internal:5000/ruum-base/node22@sha256:$(printf '%064d' 0)"
failed=0
pass() { printf 'PASS %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*"; failed=1; }

# The build pod's shape (as pod_body makes it), with a jq filter applied.
pod() {
  jq -n --arg image "$IMAGE" '{
    apiVersion: "v1", kind: "Pod",
    metadata: { name: "ruum-b-check", namespace: "ruum-builds", labels: { "ruum.managed": "ruum-builder" } },
    spec: {
      runtimeClassName: "gvisor", serviceAccountName: "ruum-build", automountServiceAccountToken: false,
      enableServiceLinks: false, restartPolicy: "Never", activeDeadlineSeconds: 600,
      dnsPolicy: "None", dnsConfig: { nameservers: ["127.0.0.1"] },
      securityContext: { runAsNonRoot: true, runAsUser: 10001, runAsGroup: 10001, fsGroup: 10001, seccompProfile: { type: "RuntimeDefault" } },
      containers: [{
        name: "build", image: $image, imagePullPolicy: "IfNotPresent", command: ["node", "-e", "0"],
        env: [{ name: "HOME", value: "/tmp" }],
        resources: { limits: { cpu: "1000m", memory: "1Gi", "ephemeral-storage": "4352Mi" }, requests: { cpu: "1000m", memory: "1Gi", "ephemeral-storage": "4352Mi" } },
        securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, runAsNonRoot: true,
          runAsUser: 10001, runAsGroup: 10001, capabilities: { drop: ["ALL"] }, seccompProfile: { type: "RuntimeDefault" } },
        volumeMounts: [{ name: "work", mountPath: "/work" }, { name: "tmp", mountPath: "/tmp" }]
      }],
      volumes: [{ name: "work", emptyDir: { sizeLimit: "2Gi" } }, { name: "tmp", emptyDir: { sizeLimit: "2Gi" } }]
    } }' | jq "$1"
}

# dry JSON: the server's answer to a dry run of JSON, tried again after a network error.
dry() { knet dry_once "$1"; }
dry_once() { printf '%s\n' "$1" | kubectl apply --dry-run=server -f -; }
# refused WHAT JSON: the object must be refused by a rule: the admission policy, or one that the API server
# asks before it (the pod security level of the namespace, a runtime class that does not exist). The line says
# which one it was: a refusal by an earlier rule does not show that the admission policy has its own.
refused() {
  local out json="$2"
  [[ -n "$json" ]] || { fail "not checked: $1 (the test could not make it)"; return; }
  if out="$(dry "$json")"; then
    fail "$NS admits $1"
  elif [[ "$out" == *ValidatingAdmissionPolicy*denied* ]]; then
    pass "$NS refuses $1 (admission policy)"
  elif [[ "$out" == *'violates PodSecurity'* ]]; then
    pass "$NS refuses $1 (pod security level)"
  elif [[ "$out" == *'pod rejected: RuntimeClass'* ]]; then
    pass "$NS refuses $1 (no such runtime class)"
  else
    fail "not checked: $1: $(tail -n 1 <<<"$out" | head -c 300)"
  fi
}

if out="$(dry "$(pod .)")"; then
  pass "a pod in the shape of a build pod passes the admission rules of $NS (dry run; the positive control)"
else
  fail "the build pod's shape is refused in $NS: $(head -c 300 <<<"$out")"
fi
while IFS='|' read -r what filter; do
  refused "a pod with $what" "$(pod "$filter")"
done <<'CASES'
no runtime class gvisor|del(.spec.runtimeClassName)
the runtime class runc|.spec.runtimeClassName = "runc"
an automounted token|.spec.automountServiceAccountToken = true
another ServiceAccount|.spec.serviceAccountName = "default"
a Secret volume|.spec.volumes += [{ name: "s", secret: { secretName: "x" } }]
a projected token|.spec.volumes += [{ name: "p", projected: { sources: [{ serviceAccountToken: { path: "t" } }] } }]
an init container|.spec.initContainers = [.spec.containers[0] | .name = "init"]
a second container|.spec.containers += [.spec.containers[0] | .name = "two"]
an image by tag|.spec.containers[0].image = "registry.ruum.internal:5000/ruum-base/node22:latest"
an image of another registry|.spec.containers[0].image = "docker.io/library/node@sha256:0000000000000000000000000000000000000000000000000000000000000000"
an app image|.spec.containers[0].image = "registry.ruum.internal:5000/ruum/t/a@sha256:0000000000000000000000000000000000000000000000000000000000000000"
a value from a Secret|.spec.containers[0].env += [{ name: "X", valueFrom: { secretKeyRef: { name: "x", key: "y" } } }]
envFrom|.spec.containers[0].envFrom = [{ configMapRef: { name: "x" } }]
the host network|.spec.hostNetwork = true
no deadline|del(.spec.activeDeadlineSeconds)
restartPolicy Always|.spec.restartPolicy = "Always"
no memory limit|del(.spec.containers[0].resources.limits.memory)
a writable root|.spec.containers[0].securityContext.readOnlyRootFilesystem = false
a memory-backed volume|.spec.volumes[0].emptyDir.medium = "Memory"
a volume without a size limit|del(.spec.volumes[0].emptyDir.sizeLimit)
CASES
refused "a Secret (a build has none)" "$(jq -n --arg ns "$NS" '{ apiVersion: "v1", kind: "Secret", metadata: { name: "ruum-check", namespace: $ns }, stringData: { a: "b" } }')"
[[ $failed == 0 ]] && echo "build-check: the admission rules of $NS hold" || echo "build-check: FAILED"
exit "$failed"
