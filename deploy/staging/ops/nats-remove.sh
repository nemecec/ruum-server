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
# The check pod goes on every way out, or the next step would take it for a workload.
check_made=""
on_exit() {
  [[ -z "$check_made" ]] || pod_gone "$NS" "$POD" || printf 'nats-remove: delete the pod %s/%s by hand\n' "$NS" "$POD" >&2
  kread_cleanup
}
trap on_exit EXIT
log() { printf 'nats-remove: %s\n' "$*"; }
die() { printf 'nats-remove: error: %s\n' "$*" >&2; exit 1; }

# `die` in a command substitution ends only that subshell, and bash does not pass `set -e` into
# one: so every VAR="$(...)" below that may die ends with `|| exit 1`, and no such call stands
# inside a test or a for loop's list.
# read_or_die WHAT COMMAND...: the answer of a cluster read; a read that fails stops the script.
read_or_die() {
  local what="$1"
  shift
  kread "$@" || die "cannot read $what: $(kread_err)"
}
# items WHAT COMMAND...: the names in a JSON list, one per line. An answer that is not a list (an
# empty one too: a cut read can end well) stops the script; it never counts as "none".
items() {
  local what="$1" doc
  shift
  doc="$(read_or_die "$what" "$@")" || exit 1
  jq -er 'if type == "array" then . elif (.items | type) == "array" then .items else error("no list") end | map(.metadata.name // .name) | if all(type == "string") then join("\n") else error("no name") end' <<<"$doc" 2>/dev/null ||
    die "cannot read $what: the answer is not a list"
}
# Helm 4 lists the releases of every status without a flag, also a pending or a failed one.
releases() { items "the helm releases of $NS" helm list -n "$NS" -o json; }
# claims: "<name> <uid>" per volume claim, sorted.
claims() {
  local doc
  doc="$(read_or_die "the volume claims of $NS" kubectl -n "$NS" get pvc -o json)" || exit 1
  jq -er 'if (.items | type) == "array" then .items else error("no list") end | map("\(.metadata.name) \(.metadata.uid)") | sort | join("\n")' <<<"$doc" 2>/dev/null ||
    die "cannot read the volume claims of $NS: the answer is not a list"
}
# running: the pods of the namespace, and whatever could make new ones.
running() {
  local kind names
  for kind in pods statefulsets.apps deployments.apps replicasets.apps daemonsets.apps jobs.batch cronjobs.batch; do
    names="$(items "the $kind of $NS" kubectl -n "$NS" get "$kind" -o json)" || exit 1
    [[ -z "$names" ]] || sed "s#^#$kind/#" <<<"$names"
  done
}
# no_workload: stops unless neither a helm release nor a pod nor a controller is left.
no_workload() {
  local rel left
  rel="$(releases)" || exit 1
  [[ -z "$rel" ]] || die "a helm release is still in $NS ($(echo $rel)): run the platform step first"
  left="$(running)" || exit 1
  [[ -z "$left" ]] || die "pods or their controllers are still in $NS ($(echo $left))"
}

workload() {
  local ns rel before after sts left i
  ns="$(read_or_die "the namespace $NS" kubectl get namespace "$NS" --ignore-not-found -o name)" || exit 1
  [[ -n "${ns//[[:space:]]/}" ]] || return 0 # a new cluster, or after `volume --delete`
  pod_gone "$NS" "$POD" || die "could not remove a leftover pod $NS/$POD: $(kread_err)"
  rel="$(releases)" || exit 1
  if grep -qx nats <<<"$rel"; then
    # A StatefulSet can say that its claims go with it. This one does not; check, do not assume.
    sts="$(read_or_die "the StatefulSets of $NS" kubectl -n "$NS" get statefulsets -o json)" || exit 1
    jq -e 'all(.items[]; (.spec.persistentVolumeClaimRetentionPolicy.whenDeleted // "Retain") == "Retain")' >/dev/null <<<"$sts" ||
      die "a StatefulSet of $NS deletes its volume claims with itself; nothing was removed"
    before="$(claims)" || exit 1
    helm uninstall nats -n "$NS" --wait --timeout 5m >/dev/null || die "helm uninstall nats failed"
    after="$(claims)" || exit 1
    [[ "$before" == "$after" ]] || die "the volume claims of $NS changed with the uninstall"
    log "the helm release nats is uninstalled; its volume stays (ops/nats-remove.sh volume)"
  fi
  # The platform chart drops the namespace's network policies next, so no pod may be left.
  for ((i = 1; ; i++)); do
    left="$(running)" || exit 1
    [[ -n "$left" ]] || break
    ((i < 30)) || die "pods or their controllers are still in $NS ($(echo $left))"
    sleep "$KUBE_POLL"
  done
  kubectl -n "$NS" delete secret nats-auth --ignore-not-found >/dev/null || die "cannot delete the Secret $NS/nats-auth"
}

# The check pod: the shape of Pod Security "restricted", the user and group of the NATS server
# (its files are its own), the claim mounted read-only. It prints one line per entry between two
# markers, so a cut log is never taken for an empty volume. Then it waits: while it runs, it takes
# the only place for a pod that the closed namespace has (close_namespace), so that no other pod can
# come and go between the proof and the delete.
check_pod() { # <claim>
  jq -cn --arg ns "$NS" --arg name "$POD" --arg img "$IMG" --arg claim "$1" '{
    apiVersion: "v1", kind: "Pod", metadata: {name: $name, namespace: $ns},
    spec: {
      restartPolicy: "Never", automountServiceAccountToken: false,
      securityContext: {runAsNonRoot: true, runAsUser: 1000, runAsGroup: 1000, seccompProfile: {type: "RuntimeDefault"}},
      volumes: [{name: "store", persistentVolumeClaim: {claimName: $claim, readOnly: true}}],
      containers: [{
        name: "check", image: $img,
        command: ["sh", "-c", "echo NATS-CHECK-BEGIN; find /store -mindepth 1 -type d -exec echo dir {} \\; && find /store -mindepth 1 ! -type d -exec echo other {} \\; && echo NATS-CHECK-END && sleep 900"],
        resources: {requests: {cpu: "10m", memory: "16Mi"}, limits: {memory: "32Mi"}},
        securityContext: {allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: {drop: ["ALL"]}},
        volumeMounts: [{name: "store", mountPath: "/store", readOnly: true}]
      }]
    }}'
}

# prove_empty <claim>: lists the volume and stops unless it holds folders only and no stream. The
# check pod still runs after it.
prove_empty() {
  local claim="$1" phase="" out="" list i
  pod_gone "$NS" "$POD" || die "could not remove a leftover pod $NS/$POD: $(kread_err)"
  check_made=1
  check_pod "$claim" | kubectl create -f - >/dev/null || die "cannot make the pod $NS/$POD"
  # Until the last line is there, or the pod has ended without it.
  for ((i = 1; i <= 90; i++)); do
    phase="$(read_or_die "the phase of $NS/$POD" kubectl -n "$NS" get pod "$POD" -o jsonpath='{.status.phase}')" || exit 1
    if [[ "$phase" == Running || "$phase" == Failed || "$phase" == Succeeded ]]; then
      out="$(read_or_die "the log of $NS/$POD" kubectl -n "$NS" logs "$POD")" || exit 1
      [[ "$phase" == Running && "$(tail -n 1 <<<"$out")" != NATS-CHECK-END ]] || break
    fi
    sleep "$KUBE_POLL"
  done
  [[ "$phase" == Running && "$(head -n 1 <<<"$out")" == NATS-CHECK-BEGIN && "$(tail -n 1 <<<"$out")" == NATS-CHECK-END ]] ||
    die "the listing of $claim is not complete (phase ${phase:-unknown}), so nothing is proven: $(tail -n 1 <<<"$out")"
  list="$(sed '1d;$d' <<<"$out")"
  log "the claim $claim holds:"
  sed 's/^/  /' <<<"${list:-(nothing)}"
  # A file name with a line break makes a line without a known first word: refuse it too.
  if grep -vqE '^(dir|other) ' <<<"${list:-dir /}"; then die "$claim: a line of the listing is not readable; refused"; fi
  if grep -qE '^dir .*/streams/.' <<<"$list"; then die "$claim holds a JetStream stream; refused"; fi
  if grep -q '^other ' <<<"$list"; then die "$claim holds files, so it is not an empty store; refused"; fi
  log "proven: $claim holds no stream and no file"
}

# close_namespace PODS: a ResourceQuota that lets the API server refuse every new controller and
# volume claim in the namespace (what is there already stays), and more than PODS pods at a time, so that nothing can start to write to the volume
# while this script looks at it and deletes it (an older checkout's platform step, for example).
# The quota counts only when the API server has taken it over into its status.
close_namespace() {
  local i got
  jq -cn --arg ns "$NS" --arg pods "$1" '{apiVersion: "v1", kind: "ResourceQuota", metadata: {name: "nats-closed", namespace: $ns},
    spec: {hard: {pods: $pods, "count/statefulsets.apps": "0", "count/deployments.apps": "0", "count/replicasets.apps": "0",
      "count/daemonsets.apps": "0", "count/jobs.batch": "0", "count/cronjobs.batch": "0", persistentvolumeclaims: "0"}}}' |
    kubectl apply -f - >/dev/null || die "cannot close the namespace $NS (ResourceQuota nats-closed)"
  for ((i = 1; ; i++)); do
    got="$(read_or_die "the ResourceQuota nats-closed" kubectl -n "$NS" get resourcequota nats-closed -o json)" || exit 1
    jq -e --arg pods "$1" '.spec.hard.pods == $pods and .status.hard == .spec.hard' >/dev/null 2>&1 <<<"$got" && return 0
    ((i < 30)) || die "the ResourceQuota nats-closed does not come into force"
    sleep "$KUBE_POLL"
  done
}

volume() {
  local delete="$1" ns found now claim uid
  ns="$(read_or_die "the namespace $NS" kubectl get namespace "$NS" --ignore-not-found -o name)" || exit 1
  [[ -n "${ns//[[:space:]]/}" ]] || { log "no namespace $NS: nothing left to remove"; return 0; }
  pod_gone "$NS" "$POD" || die "could not remove a leftover pod $NS/$POD: $(kread_err)"
  no_workload
  if [[ "$delete" == yes ]]; then
    close_namespace 1 # the check pod
    log "the namespace $NS is closed for new workloads (to open it again: kubectl -n $NS delete resourcequota nats-closed)"
    no_workload
  fi
  found="$(claims)" || exit 1
  # NATS had one server and one claim. More than one is not what this script knows.
  [[ "$found" != *$'\n'* ]] || die "more than one volume claim in $NS ($(echo $found)); look at them by hand"
  read -r claim uid <<<"$found"
  if [[ -n "$claim" ]]; then prove_empty "$claim"; else log "no volume claim in $NS"; fi
  if [[ "$delete" != yes ]]; then
    log "nothing deleted (pass --delete to delete the claims above and the namespace $NS)"
    return 0
  fi
  # From here no pod can start at all, and only now the check pod gives up its place. Then the same
  # claim as proven, and nothing that uses it.
  close_namespace 0
  if [[ -n "$claim" ]]; then
    now="$(read_or_die "the phase of $NS/$POD" kubectl -n "$NS" get pod "$POD" -o jsonpath='{.status.phase}')" || exit 1
    [[ "$now" == Running ]] || die "the check pod ended before the namespace was closed (phase $now), so nothing is proven any more"
  fi
  pod_gone "$NS" "$POD" || die "could not remove the pod $NS/$POD: $(kread_err)"
  check_made=""
  no_workload
  now="$(claims)" || exit 1
  [[ "$now" == "$found" ]] || die "the volume claims changed during the check; nothing deleted"
  if [[ -n "$claim" ]]; then
    kubectl -n "$NS" delete pvc "$claim" --wait=true --timeout=5m >/dev/null || die "cannot delete the claim $claim"
    log "deleted the volume claim $NS/$claim ($uid)"
  fi
  kubectl delete namespace "$NS" --wait=true --timeout=5m >/dev/null || die "cannot delete the namespace $NS"
  log "deleted the namespace $NS"
}

case "$*" in
  workload) workload ;;
  volume) volume no ;;
  "volume --delete") volume yes ;;
  *) echo "usage: nats-remove.sh workload | volume [--delete]" >&2; exit 64 ;;
esac
