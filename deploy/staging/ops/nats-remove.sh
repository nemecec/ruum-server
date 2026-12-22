#!/usr/bin/env bash
# Takes NATS off staging (card O-NATS: events run in Postgres, no code ever used NATS). Two steps:
#
#   deploy/staging/ops/nats-remove.sh workload
#       The platform step runs this (k8s/apply.sh). It uninstalls the helm release nats/nats, waits
#       until no pod is left, and deletes the Secret nats/nats-auth. It never touches the volume.
#       Nothing to do is a success, so it runs in every platform step.
#
#   deploy/staging/tool.sh bash deploy/staging/ops/nats-remove.sh volume [--delete]
#       By hand, once, after a release that removed the workload. It proves that the JetStream
#       store holds no stream: a pod mounts the volume read-only and lists everything in it. An
#       empty store is folders only; one stream folder or one file of any kind refuses. Without
#       --delete it only prints the proof. With --delete it deletes the volume claim and then the
#       namespace nats. The storage class deletes the data with the claim: there is no way back.
#
# Each read of the cluster is tried again (ops/kube-read.sh); a read that keeps failing stops the
# step and is never taken for "nothing there". Exit 0 done, 1 refused or failed, 64 usage.
set -euo pipefail
IMG=busybox:1.37.0
NS=nats
POD=nats-volume-check
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
trap kread_cleanup EXIT
log() { printf 'nats-remove: %s\n' "$*"; }
die() { printf 'nats-remove: error: %s\n' "$*" >&2; exit 1; }

# read_or_die WHAT COMMAND...: the answer of a cluster read; a read that fails stops the script.
read_or_die() {
  local what="$1"
  shift
  kread "$@" || die "cannot read $what: $(kread_err)"
}
claims() { read_or_die "the volume claims of $NS" kubectl -n "$NS" get pvc -o json; }
# no_workload: stops unless neither the helm release nor any pod is left in the namespace.
no_workload() {
  local rel pods
  rel="$(read_or_die "the helm releases of $NS" helm list -n "$NS" --short)"
  [[ -z "${rel//[[:space:]]/}" ]] || die "a helm release is still in $NS ($(echo $rel)): run the platform step first"
  pods="$(read_or_die "the pods of $NS" kubectl -n "$NS" get pods -o name)"
  [[ -z "${pods//[[:space:]]/}" ]] || die "pods are still in $NS ($(echo $pods))"
}

workload() {
  local rel before after sts pods i
  rel="$(read_or_die "the helm releases of $NS" helm list -n "$NS" --short)"
  if grep -qx nats <<<"$rel"; then
    # A StatefulSet can say that its claims go with it. This one does not; check, do not assume.
    sts="$(read_or_die "the StatefulSets of $NS" kubectl -n "$NS" get statefulsets -o json)"
    jq -e 'all(.items[]; (.spec.persistentVolumeClaimRetentionPolicy.whenDeleted // "Retain") == "Retain")' >/dev/null <<<"$sts" ||
      die "a StatefulSet of $NS deletes its volume claims with itself; nothing was removed"
    before="$(claims | jq -r '.items[].metadata.uid' | sort)"
    helm uninstall nats -n "$NS" --wait --timeout 5m >/dev/null || die "helm uninstall nats failed"
    after="$(claims | jq -r '.items[].metadata.uid' | sort)"
    [[ "$before" == "$after" ]] || die "the volume claims of $NS changed with the uninstall"
    log "the helm release nats is uninstalled; its volume stays (ops/nats-remove.sh volume)"
  fi
  # The platform chart drops the namespace's network policies next, so no pod may be left.
  for ((i = 1; ; i++)); do
    pods="$(read_or_die "the pods of $NS" kubectl -n "$NS" get pods -o name)"
    [[ -n "${pods//[[:space:]]/}" ]] || break
    ((i < 30)) || die "pods are still in $NS ($(echo $pods))"
    sleep "$KUBE_POLL"
  done
  kubectl -n "$NS" delete secret nats-auth --ignore-not-found >/dev/null || die "cannot delete the Secret $NS/nats-auth"
}

# The check pod: the shape of Pod Security "restricted", the user and group of the NATS server
# (its files are its own), the claim mounted read-only. It prints one line per entry between two
# markers, so a cut log is never taken for an empty volume.
check_pod() { # <claim>
  jq -cn --arg ns "$NS" --arg name "$POD" --arg img "$IMG" --arg claim "$1" '{
    apiVersion: "v1", kind: "Pod", metadata: {name: $name, namespace: $ns},
    spec: {
      restartPolicy: "Never", automountServiceAccountToken: false,
      securityContext: {runAsNonRoot: true, runAsUser: 1000, runAsGroup: 1000, seccompProfile: {type: "RuntimeDefault"}},
      volumes: [{name: "store", persistentVolumeClaim: {claimName: $claim, readOnly: true}}],
      containers: [{
        name: "check", image: $img,
        command: ["sh", "-c", "echo NATS-CHECK-BEGIN; find /store -mindepth 1 -type d -exec echo dir {} \\; && find /store -mindepth 1 ! -type d -exec echo other {} \\; && echo NATS-CHECK-END"],
        resources: {requests: {cpu: "10m", memory: "16Mi"}, limits: {memory: "32Mi"}},
        securityContext: {allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: {drop: ["ALL"]}},
        volumeMounts: [{name: "store", mountPath: "/store", readOnly: true}]
      }]
    }}'
}

# prove_empty <claim>: lists the volume and stops unless it holds folders only and no stream.
prove_empty() {
  local claim="$1" phase out list
  pod_gone "$NS" "$POD" || die "could not remove a leftover pod $NS/$POD: $(kread_err)"
  check_pod "$claim" | kubectl create -f - >/dev/null || die "cannot make the pod $NS/$POD"
  phase="$(pod_end "$NS" "$POD" 60)" || die "the pod $NS/$POD did not end (phase '${phase:-unknown}'): $(kread_err)"
  out="$(read_or_die "the log of $NS/$POD" kubectl -n "$NS" logs "$POD")"
  pod_gone "$NS" "$POD" || die "could not remove the pod $NS/$POD: $(kread_err)"
  [[ "$phase" == Succeeded && "$(head -n 1 <<<"$out")" == NATS-CHECK-BEGIN && "$(tail -n 1 <<<"$out")" == NATS-CHECK-END ]] ||
    die "the listing of $claim is not complete (phase $phase), so nothing is proven: $(tail -n 1 <<<"$out")"
  list="$(sed '1d;$d' <<<"$out")"
  log "the claim $claim holds:"
  sed 's/^/  /' <<<"${list:-(nothing)}"
  # A file name with a line break makes a line without a known first word: refuse it too.
  if grep -vqE '^(dir|other) ' <<<"${list:-dir /}"; then die "$claim: a line of the listing is not readable; refused"; fi
  if grep -qE '^dir .*/streams/.' <<<"$list"; then die "$claim holds a JetStream stream; refused"; fi
  if grep -q '^other ' <<<"$list"; then die "$claim holds files, so it is not an empty store; refused"; fi
  log "proven: $claim holds no stream and no file"
}

volume() {
  local delete="$1" ns doc now claim names
  ns="$(read_or_die "the namespace $NS" kubectl get namespace "$NS" --ignore-not-found -o name)"
  [[ -n "${ns//[[:space:]]/}" ]] || { log "no namespace $NS: nothing left to remove"; return 0; }
  no_workload
  doc="$(claims)"
  names="$(jq -r '.items[].metadata.name' <<<"$doc")"
  for claim in $names; do prove_empty "$claim"; done
  [[ -n "$names" ]] || log "no volume claim in $NS"
  if [[ "$delete" != yes ]]; then
    log "nothing deleted (pass --delete to delete the claims above and the namespace $NS)"
    return 0
  fi
  # The same claims as proven above, and still nothing that could have written to them.
  no_workload
  now="$(claims)"
  [[ "$(jq -c '[.items[].metadata.uid] | sort' <<<"$now")" == "$(jq -c '[.items[].metadata.uid] | sort' <<<"$doc")" ]] ||
    die "the volume claims changed during the check; nothing deleted"
  for claim in $names; do
    kubectl -n "$NS" delete pvc "$claim" --wait=true --timeout=5m >/dev/null || die "cannot delete the claim $claim"
    log "deleted the volume claim $NS/$claim"
  done
  kubectl delete namespace "$NS" --wait=true --timeout=5m >/dev/null || die "cannot delete the namespace $NS"
  log "deleted the namespace $NS"
}

case "$*" in
  workload) workload ;;
  volume) volume no ;;
  "volume --delete") volume yes ;;
  *) echo "usage: nats-remove.sh workload | volume [--delete]" >&2; exit 64 ;;
esac
