#!/usr/bin/env bash
# Network policy probe of staging (backlog O-24). Runs in the tools container (kubectl):
#
#   deploy/staging/status.sh --netpol      (or: deploy/staging/tool.sh bash deploy/staging/ops/netpol-probe.sh)
#
# Tests TCP reachability from an unknown pod in a temporary namespace, from ephemeral containers
# inside the real ruum-server, edge and (card I-6) gateway pods (same network identity, no fake pod
# behind their Services), and from a sandbox: a pod of the runtime class gvisor in ruum-apps; and
# the cluster registry from an unknown pod on every node. Prints PASS/FAIL per path.
# A probe whose output lacks the answer of a path (the admin tunnel dropped, "Unable to connect to
# the server: EOF", or a probe pod that printed nothing) runs again, up to NETPOL_PROBE_TRIES
# times (default 3, NETPOL_PROBE_PAUSE seconds apart, default 5). A path still without an answer
# is an infrastructure error, not a policy result: an INFRA line with the probe's last error line
# (card REL-2). Every answer of every try counts: a wrong answer in a try that lost the tunnel half
# way is still a FAIL, also when a later try answers right (the nc in the cluster ran; the tunnel
# only carries its output).
# A probe pod that finds no room on its node (OutOfcpu, OutOfmemory, Unschedulable; card OPS-13) is
# deleted and made again every NETPOL_PROBE_ROOM_PAUSE seconds (default 20), with a WAIT line saying
# what it waits for. The whole run waits until NETPOL_PROBE_ROOM_WAIT seconds (default 1020) after
# its first pod without room, not that long for each pod: the room is that of test apps that the
# checks before this one woke, and an app sleeps 15 minutes after its last call (Node22Settings
# idle_timeout; the sweep of 5 s and the end of the pod come on top). When there is still no room
# then, the check FAILS with "not checked: no room on <node>" (never PASS or SKIP).
# A deploy leaves pods of the release before that still end (a server up to 55 s). An address that
# ends in the middle of the run answers "closed" to everybody, and a debug container ends with its
# pod. So the run first waits, at most ENDING_WAIT seconds, until no pod in ruum and edge is ending;
# when one still ends then, or the pods cannot be read, a check could not run (integration 52:
# release.sh runs this probe right after the deploy).
# Exit 1 on any FAIL from a wrong answer (or policy failure), else 3 when a check could not run
# (for example no room on a node, or a cluster read failed), else 2 on any INFRA line, else 0.
# A bad NETPOL_PROBE_* setting exits 64 (a usage error, not the infrastructure).
# The probe pods have fixed names: a pod of the same name that a dropped tunnel left behind is
# deleted, and read as gone, before each try makes it again, and each finished probe pod is deleted
# and read as gone before the next one starts (cards OPS-8 and OPS-13, ops/kube-read.sh pod_gone);
# a leftover that cannot be removed leaves that try without an answer. A finished pod that cannot be
# removed is a WARNING that names it; the end of the run tries once more, and every probe pod ends
# itself (activeDeadlineSeconds), so none keeps its room.
# Not read-only: it creates the namespace netpol-probe (deleted on exit), a short sandbox pod in
# ruum-apps, and adds an ephemeral container to one ruum-server pod, one edge pod and one gateway
# pod (Kubernetes keeps finished ephemeral
# containers in the pod spec until the pod is replaced; they use no resources).
# The expected paths follow charts/platform/templates/networkpolicies.yaml; change both together.
set -uo pipefail
IMG=busybox:1.37.0
fail=0
unrun=0
infra=0
TRIES="${NETPOL_PROBE_TRIES:-3}"
PAUSE="${NETPOL_PROBE_PAUSE:-5}"
ROOM_WAIT="${NETPOL_PROBE_ROOM_WAIT:-1020}"
ROOM_PAUSE="${NETPOL_PROBE_ROOM_PAUSE:-20}"
[[ "$TRIES" =~ ^[1-9][0-9]?$ ]] || { echo "netpol probe: NETPOL_PROBE_TRIES must be 1-99"; exit 64; }
[[ "$PAUSE" =~ ^[0-9]+$ ]] || { echo "netpol probe: NETPOL_PROBE_PAUSE must be a number"; exit 64; }
[[ "$ROOM_WAIT" =~ ^[0-9]{1,4}$ ]] || { echo "netpol probe: NETPOL_PROBE_ROOM_WAIT must be 0-9999"; exit 64; }
[[ "$ROOM_PAUSE" =~ ^[0-9]{1,4}$ ]] || { echo "netpol probe: NETPOL_PROBE_ROOM_PAUSE must be 0-9999"; exit 64; }
ROOM_WAIT=$((10#$ROOM_WAIT)) ROOM_PAUSE=$((10#$ROOM_PAUSE)) # 0900 is 900, not an octal number
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
# Files, not variables: the probes run in $(...).
ROOM_END="$KREAD_ERR.room-end" # when the waiting for room ends (epoch seconds), once it began
PODS="$KREAD_ERR.pods"         # "<namespace> <name>" of each probe pod not yet read as gone
UNSURE="$KREAD_ERR.unsure"     # "<namespace> <name>" of each creation that failed and showed no pod yet
ENDING_WAIT=180
trap probe_exit EXIT
# Live WAIT lines and cleanup warnings go to fd 4 so $(probe ...) and $(iso_peer ...) never swallow them.
exec 4>&2
T_PG=pg-rw.data.svc.cluster.local:5432
T_SPICE_HTTP=spicedb.authz.svc.cluster.local:8443
T_SPICE_GRPC=spicedb.authz.svc.cluster.local:50051
T_ZITADEL=zitadel.auth.svc.cluster.local:8080
T_MAIL=mailpit.ops.svc.cluster.local:1025
# Mailpit's web UI holds every mail that ruum-server sent (sign-in links, invitations): no pod
# reaches it, also not ruum-server, which reaches the same pod on 1025 (that path open is the
# control that Mailpit runs). It took the place of NATS (card O-NATS).
T_MAIL_UI=mailpit.ops.svc.cluster.local:8025
T_SERVER=ruum-server.ruum.svc.cluster.local:8491
T_SERVER_INT=ruum-server-internal.ruum.svc.cluster.local:8493
T_EDGE=ruum-edge.edge.svc.cluster.local:80

# One shell line that tries every target and prints "<target> open|closed".
probe_cmd() {
  local s=""
  for t in "$@"; do
    s+="if nc -z -w 3 ${t%:*} ${t##*:} 2>/dev/null; then echo '$t open'; else echo '$t closed'; fi; "
  done
  printf '%s' "$s"
}

# answers <output> <target>: every answer of the probe for the target, one "<try> open|closed"
# line per answer, in order (the output of `probe`: the tries are separated by marker lines). Only
# a whole line "<target> open|closed" counts (a trailing CR dropped), so an error message that
# names the target does not.
answers() {
  awk -v t="$2" -v m="$TRY_MARK" '{ sub(/\r$/, "") } $0 ~ "^" m " [0-9]+$" { try = $NF; next }
    $1 == t && NF == 2 && ($2 == "open" || $2 == "closed") { print (try == "" ? 1 : try), $2 }' <<<"$1"
}

# The marker lines `probe` and `run_probe_pod` print. Each has more than two fields, so it is never
# an answer.
TRY_MARK="--- netpol-probe try"
NO_ROOM_MARK="--- netpol-probe no-room"

# pod_no_room <pod json>: prints "<Reason>: <message>" when the pod found no room on a node
# (kubelet OutOfcpu or OutOfmemory on a pinned pod, or scheduler PodScheduled=False Unschedulable),
# else nothing.
pod_no_room() {
  jq -r '
    def clean: gsub("[\r\n\t]+"; " ");
    if .status.reason == "OutOfcpu" or .status.reason == "OutOfmemory" then
      "\(.status.reason)\(if (.status.message // "") != "" then ": \(.status.message | clean)" else "" end)"
    else
      ([.status.conditions[]? | select(.type == "PodScheduled" and .status == "False" and .reason == "Unschedulable")
        | "\(.reason)\(if (.message // "") != "" then ": \(.message | clean)" else "" end)"] | first // "")
    end' <<<"$1" 2>/dev/null
}

# no_room_reason <output>: the "not checked: no room on ..." line from a probe that found no room
# to the end, else nothing.
no_room_reason() {
  awk -v m="$NO_ROOM_MARK" '$0 == m { if (getline > 0) print; exit }' <<<"$1"
}

# room_again <namespace/name> <where> <reason>: a pod found no room. Says so on fd 4, waits
# ROOM_PAUSE seconds (never past the end of the waiting) and answers yes, or answers no when the
# waiting of this run is over (ROOM_WAIT seconds after its first pod without room).
room_again() {
  local now left pause="$ROOM_PAUSE"
  now="$(date +%s)"
  [[ -s "$ROOM_END" ]] || echo "$((now + ROOM_WAIT))" >"$ROOM_END"
  left=$(($(<"$ROOM_END") - now))
  ((left > 0)) || return 1
  ((pause <= left)) || pause="$left"
  echo "WAIT $1: waiting for room on $2 ($3); trying again in ${pause}s (at most ${left}s more in this run)" >&4
  sleep "$pause"
}

# make_pod <namespace> <name> <kubectl run arguments...>: makes a probe pod and notes it for
# probe_exit. The API server can have made it although the answer was lost: so note it first, and
# drop_pod it after a failure too. The error is in $KREAD_ERR.
make_pod() {
  local ns="$1" name="$2"
  shift 2
  echo "$ns $name" >>"$PODS"
  kubectl -n "$ns" run "$name" --restart=Never "$@" >/dev/null 2>"$KREAD_ERR" </dev/null
}

# not_made <namespace> <name>: after a make_pod that failed: yes only when a read says that the pod is
# not there. A pod that is there, or may be there (the read fails), can already have answered: its
# log counts.
not_made() {
  local left
  left="$(kread kubectl -n "$1" get pod "$2" --ignore-not-found -o name)" && [[ -z "${left//[[:space:]]/}" ]]
}

# drop_pod <namespace> <name>: deletes a probe pod and reads that it is gone, or warns on fd 4.
# Leaves $KREAD_ERR as it was: the caller may still have to say why it drops the pod.
drop_pod() {
  local keep rest
  keep="$(cat "$KREAD_ERR")"
  if pod_gone "$1" "$2"; then
    rest="$(grep -vxF "$1 $2" "$PODS" 2>/dev/null)"
    if [[ -n "$rest" ]]; then echo "$rest" >"$PODS"; else : >"$PODS"; fi
  else
    echo "WARNING the probe pod $1/$2 could not be removed: $(kread_err)" >&4
  fi
  printf '%s' "$keep" >"$KREAD_ERR"
}

# late_pods: after the last probe: a creation that failed and showed no pod can have made its pod
# after a later try of the same name had answered and was removed. Nobody read the answers of such a
# pod, so the run does not pass (unrun=1); probe_exit removes it. The API server ends a request after
# 60 s, so such a creation is looked for only after that time.
late_pods() {
  local ns name
  [[ ! -s "$UNSURE" ]] || sleep 60
  while read -r ns name <&5; do
    not_made "$ns" "$name" && continue
    echo "FAIL the probe pod $ns/$name: not checked: a creation that had failed made it after its probe (or it could not be read), and nobody read its answers"
    unrun=1
  done 5< <(sort -u "$UNSURE" 2>/dev/null)
}

# probe_exit: removes what drop_pod could not (or a stopped run left), and the files. The pods of
# the namespace netpol-probe go with it.
probe_exit() {
  local ns name
  while read -r ns name <&5; do
    [[ "$ns" == netpol-probe ]] || pod_gone "$ns" "$name" ||
      echo "WARNING the probe pod $ns/$name is still there: $(kread_err). Remove it: kubectl -n $ns delete pod $name" >&2
  done 5< <(cat "$PODS" "$UNSURE" 2>/dev/null | sort -u) # one of the files may be missing
  rm -f "$ROOM_END" "$PODS" "$UNSURE"
  kread_cleanup
}

# run_probe_pod <namespace> <name> <container> <node or -> <kubectl run arguments...>: runs a pod
# that ends by itself, prints its container's log and removes it. A pod without room is made again
# (room_again); without room to the end it prints NO_ROOM_MARK and "not checked: no room on <node>
# (<reason>)". Not `kubectl run --rm -i`: that loses the reason why a pod did not start. The log is
# read on every way out: what a broken try answered counts. So does a pod that the API server makes
# late, after the error of its creation and the read that did not find it: the next try deletes
# nothing first, its creation then fails because the pod is there, and that pod's log is read. One
# that comes even later is found by late_pods.
run_probe_pod() {
  local ns="$1" name="$2" container="$3" where="$4" json why phase unread i rc err lost
  shift 4
  [[ "$where" != - ]] || where="any node"
  while :; do
    if ! grep -qxF "$ns $name" "$UNSURE" 2>/dev/null && ! pod_gone "$ns" "$name"; then
      echo "could not remove a leftover probe pod $ns/$name: $(kread_err)"
      return 1
    fi
    lost=0
    if ! make_pod "$ns" "$name" "$@"; then
      lost=1
      err="$(kread_err)"
      if not_made "$ns" "$name"; then
        echo "the probe pod $ns/$name was not made: $err"
        echo "$ns $name" >>"$UNSURE" # not drop_pod: that could delete a late pod with its answers
        return 1
      fi
    fi
    why="" phase="" unread=0
    for ((i = 1; i <= 90; i++)); do
      if json="$(kread --nonempty kubectl -n "$ns" get pod "$name" -o json)"; then
        unread=0
        why="$(pod_no_room "$json")"
        phase="$(jq -r '.status.phase // ""' <<<"$json" 2>/dev/null)"
        [[ -z "$why" && "$phase" != Succeeded && "$phase" != Failed ]] || break
      else
        unread=$((unread + 1))
        ((unread < 2)) || break
      fi
      sleep "$KUBE_POLL"
    done
    [[ -n "$why" ]] || break
    drop_pod "$ns" "$name"
    room_again "$ns/$name" "$where" "$why" && continue
    printf '%s\nnot checked: no room on %s (%s)\n' "$NO_ROOM_MARK" "$where" "$why"
    return 3
  done
  rc=0
  [[ $unread == 0 ]] || { echo "could not read the probe pod $ns/$name: $(kread_err)"; rc=1; }
  kubectl -n "$ns" logs "$name" -c "$container" 2>&1 </dev/null || rc=1
  if [[ $lost == 1 && ($unread != 0 || $rc != 0) ]]; then
    # The creation failed, and nobody could read whether its pod is there or what it answered. As
    # above: no drop_pod, the next try reads a pod that is there, and late_pods looks once more.
    echo "$ns $name" >>"$UNSURE"
    return 1
  fi
  if [[ $unread == 0 && "$phase" != Succeeded ]]; then
    # Also the kubelet's other reasons (OutOfpods, Evicted, DeadlineExceeded).
    echo "the probe pod $ns/$name did not run to its end (phase ${phase:-unknown}$(jq -r '.status | select(.reason) | ", \(.reason): \(.message // "" | gsub("[\r\n\t]+"; " "))"' <<<"$json" 2>/dev/null))"
    rc=1
  fi
  drop_pod "$ns" "$name"
  return "$rc"
}

# probe <function> <args...> -- <targets...>: runs `<function> <args...> <targets...>` and prints
# the output of every try, each after a marker line "$TRY_MARK <n>"; runs it again (at most TRIES
# times in all) while a target has no answer in any try. The outputs of all tries are kept, so a
# wrong answer of a broken try is not lost. Each function cleans up what a broken earlier try left
# behind. A try that found no room to the end is the last one.
probe() {
  local fn="$1" args=() targets=() out="" one t i missing
  shift
  while [[ $# -gt 0 && "$1" != -- ]]; do args+=("$1"); shift; done
  shift
  targets=("$@")
  for ((i = 1; i <= TRIES; i++)); do
    one="$("$fn" ${args[@]+"${args[@]}"} "${targets[@]}" 2>&1)"
    out+="$TRY_MARK $i"$'\n'"$one"$'\n'
    missing=0
    for t in "${targets[@]}"; do [[ -n "$(answers "$out" "$t")" ]] || missing=$((missing + 1)); done
    [[ $missing == 0 ]] && break
    [[ -z "$(no_room_reason "$one")" ]] || break
    if ((i < TRIES)); then
      echo "RETRY $fn ${args[*]-}: $missing of ${#targets[@]} paths without an answer (try $i of $TRIES): $(last_error "$one")" >&2
      sleep "$PAUSE"
    fi
  done
  printf '%s' "$out"
}

# last_error <output>: the last line of the output that is neither an answer nor a marker (a
# kubectl or tunnel error), or a note that the probe printed nothing else.
last_error() {
  local e
  e="$(awk -v m="$TRY_MARK" -v r="$NO_ROOM_MARK" '!(NF == 2 && ($2 == "open" || $2 == "closed")) && $0 !~ "^" m " [0-9]+$" && $0 != r && NF > 0' <<<"$1" | tail -n 1)"
  printf '%s' "${e:-the probe printed no answer and no error}"
}

# check <who> <output> <target> <want>: FAIL (fail=1) when any try answered other than <want> (a
# wrong answer is never retried away); FAIL (unrun=1) when no try answered because the probe pod
# had no room to the end; INFRA when no try answered for another reason; else PASS. A target without
# an address (its read failed, or a Service without one) is FAIL (unrun=1): nc fails on it, and that
# looks closed.
check() {
  local all wrong noroom
  if [[ ! "$3" =~ ^[a-z0-9][a-z0-9.-]*:[0-9]+$ ]]; then
    echo "FAIL $1 -> $3: not checked: its address could not be read"; unrun=1
    return
  fi
  all="$(answers "$2" "$3")"
  wrong="$(awk -v w="$4" '$2 != w { printf "%s\x27%s\x27 (try %s)", (n++ ? ", " : ""), $2, $1 }' <<<"$all")"
  if [[ -z "$all" ]]; then
    noroom="$(no_room_reason "$2")"
    if [[ -n "$noroom" ]]; then
      echo "FAIL $1 -> $3: $noroom"; unrun=1
    else
      echo "INFRA $1 -> $3: no answer after $TRIES tries (not a policy result): $(last_error "$2")"; infra=1
    fi
  elif [[ -n "$wrong" ]]; then
    echo "FAIL $1 -> $3: got $wrong, want $4"; fail=1
  else echo "PASS $1 -> $3 $4"; fi
}

# pod_probe <name> <node or -> <targets...>: an unknown pod in netpol-probe (on that node, unless
# -) that probes the targets.
pod_probe() {
  local name="$1" node="$2" spec
  shift 2
  spec='{"spec":{"activeDeadlineSeconds":300,'
  [[ "$node" == - ]] || spec+='"nodeName":"'"$node"'",'
  spec+='"securityContext":{"runAsNonRoot":true,"runAsUser":65534,"seccompProfile":{"type":"RuntimeDefault"}},"containers":[{"name":"'"$name"'","image":"'$IMG'","command":["sh","-c","'"$(probe_cmd "$@")"'"],"securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}}]}}'
  run_probe_pod netpol-probe "$name" "$name" "$node" --image="$IMG" --overrides="$spec"
}

# sandbox_probe <name> <targets...>: a sandbox pod in ruum-apps (sandbox_spec) that probes the
# targets.
sandbox_probe() {
  local name="$1" sb_spec
  shift
  sb_spec="$(sandbox_spec "$(probe_cmd "$@")")"
  run_probe_pod ruum-apps "$name" sandbox-probe - --image="$IMG" --overrides="$sb_spec"
}

# sandbox_spec <shell command>: the pod overrides of a sandbox probe in ruum-apps. The admission
# rules of ruum-apps (k8s/manifests/apps-admission.yaml, I6-20) admit only the shape of a sandbox
# with its supervisor, so the probe pod has the shape of the positive control of
# ops/gvisor-check.sh (pod_spec): the ServiceAccount ruum-sandbox, the init container
# ruum-supervisor (here only `true`) that mounts only ruum-bin, ruum-bin read-only in the app
# container, and the one projected token of the audience ruum-supervisor (600 s). The app
# container runs the probe. The network policies of ruum-apps select every pod ({}), so this
# pod gets the same rules as a real sandbox.
sandbox_spec() {
  jq -cn --arg img "$IMG" --arg cmd "$1" '{spec: {
  restartPolicy: "Never", activeDeadlineSeconds: 300,
  runtimeClassName: "gvisor",
  serviceAccountName: "ruum-sandbox",
  automountServiceAccountToken: false,
  securityContext: { runAsNonRoot: true, runAsUser: 65534, runAsGroup: 65534, seccompProfile: { type: "RuntimeDefault" } },
  volumes: [{name: "ruum-bin", emptyDir: {medium: "Memory"}},
    {name: "ruum-id", projected: {sources: [{serviceAccountToken: {path: "token", audience: "ruum-supervisor", expirationSeconds: 600}}]}}],
  containers: [{
    name: "sandbox-probe", image: $img, command: ["sh", "-c", $cmd],
    resources: { requests: { cpu: "10m", memory: "16Mi" }, limits: { memory: "32Mi" } },
    securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } },
    volumeMounts: [{name: "ruum-bin", mountPath: "/ruum/bin", readOnly: true}, {name: "ruum-id", mountPath: "/ruum/id", readOnly: true}]
  }]
}} | .spec.initContainers = [.spec.containers[0] | .name = "ruum-supervisor" | .command = ["true"] | .volumeMounts = [{name: "ruum-bin", mountPath: "/ruum/bin"}]]'
}

ALL=("$T_PG" "$T_SPICE_HTTP" "$T_SPICE_GRPC" "$T_ZITADEL" "$T_MAIL" "$T_MAIL_UI" "$T_SERVER" "$T_SERVER_INT" "$T_EDGE")

# no_pod_ends: waits until no pod of the namespaces ruum and edge is ending. Exit 1 when one still
# ends after ENDING_WAIT seconds, or a read failed; the reason is on stdout.
no_pod_ends() {
  local ns json names ending end said=""
  end=$(($(date +%s) + ENDING_WAIT))
  while :; do
    ending=""
    for ns in ruum edge; do
      if ! json="$(kread --nonempty kubectl -n "$ns" get pods -o json)" ||
        ! names="$(jq -er '[.items[] | select(.metadata.deletionTimestamp != null) | .metadata.name] | join(" ")' <<<"$json" 2>/dev/null)"; then
        echo "cannot read the pods of $ns: $(kread_err)"
        return 1
      fi
      [[ -z "$names" ]] || ending+="${ending:+ }$names"
    done
    [[ -n "$ending" ]] || return 0
    (($(date +%s) < end)) || { echo "still ending after $ENDING_WAIT s: $ending"; return 1; }
    [[ -n "$said" ]] || echo "WAIT pods of the release before still end: $ending" >&4
    said=1
    sleep 5
  done
}
if ! why="$(no_pod_ends)"; then
  echo "FAIL the pods of the release before: not checked: $why, so an address that ends could look closed"; unrun=1
fi

# 1. An unknown pod: every platform port is closed to it.
# The namespace of a run just before may still end: a pod that is made in it goes away with it. No fresh
# namespace, no probe: the run stops here, as a check that could not run.
no_namespace() { echo "FAIL the namespace netpol-probe: not checked: $1"; echo "netpol probe: FAILED (a check could not run)"; exit 3; }
kubectl delete namespace netpol-probe --ignore-not-found --wait=true --timeout=180s >/dev/null 2>"$KREAD_ERR" ||
  no_namespace "the one of the run before does not go away: $(kread_err)"
trap 'kubectl delete namespace netpol-probe --wait=false >/dev/null 2>&1; probe_exit' EXIT
# A create whose answer was lost runs again and finds its own namespace.
knet kubectl create namespace netpol-probe >"$KREAD_ERR" || grep -q AlreadyExists "$KREAD_ERR" || no_namespace "it cannot be made: $(kread_err)"
knet kubectl label namespace netpol-probe pod-security.kubernetes.io/enforce=restricted >"$KREAD_ERR" ||
  no_namespace "it cannot get its label: $(kread_err)"
out="$(probe pod_probe probe - -- "${ALL[@]}")"
for t in "${ALL[@]}"; do check unknown-pod "$out" "$t" closed; done

# 2./3. Inside the real pods, through an ephemeral container (restricted profile).
inside() { # inside <ns> <selector> <targets...>
  local ns="$1" sel="$2" pod name out
  shift 2
  pod="$(kubectl -n "$ns" get pods -l "$sel" -o jsonpath='{.items[0].metadata.name}' 2>&1)" ||
    { echo "cannot find a pod $sel in $ns: $pod"; return 1; }
  [[ -n "$pod" ]] || { echo "no pod $sel in $ns"; return 1; }
  name="probe-$(date +%s)-$RANDOM"
  out="$(kubectl -n "$ns" debug "$pod" --profile=restricted --image=$IMG -c "$name" --quiet -- sh -c "$(probe_cmd "$@")" 2>&1 >/dev/null)" ||
    { echo "kubectl debug $ns/$pod failed: $(tail -n 1 <<<"$out")"; return 1; }
  for _ in $(seq 1 30); do
    kubectl -n "$ns" get pod "$pod" -o jsonpath="{.status.ephemeralContainerStatuses[?(@.name=='$name')].state.terminated.reason}" 2>/dev/null | grep -q . && break
    sleep 2
  done
  kubectl -n "$ns" logs "$pod" -c "$name" 2>&1
}

out="$(probe inside ruum app=ruum-server -- "${ALL[@]}")"
check ruum-server "$out" "$T_PG" open
check ruum-server "$out" "$T_SPICE_HTTP" open
check ruum-server "$out" "$T_SPICE_GRPC" closed
check ruum-server "$out" "$T_ZITADEL" closed
check ruum-server "$out" "$T_MAIL" open
check ruum-server "$out" "$T_MAIL_UI" closed
check ruum-server "$out" "$T_EDGE" closed

out="$(probe inside edge app=ruum-edge -- "${ALL[@]}")"
check edge "$out" "$T_SERVER" open
check edge "$out" "$T_SERVER_INT" open
check edge "$out" "$T_ZITADEL" open
check edge "$out" "$T_PG" closed
check edge "$out" "$T_SPICE_HTTP" closed
check edge "$out" "$T_MAIL" closed
check edge "$out" "$T_MAIL_UI" closed

# 4. The app runtime (card I-6), when the release has it.
if ! gw="$(kread kubectl -n ruum get pods -l app=ruum-gateway -o name)"; then
  echo "FAIL the app runtime: not checked: cannot read the ruum-gateway pods: $(kread_err)"; unrun=1
elif [[ -z "${gw//[[:space:]]/}" ]]; then
  echo "SKIP the app runtime: no ruum-gateway pod (a release without it)"
else
  T_GW=ruum-gateway.ruum.svc.cluster.local:8494
  T_EG=ruum-egress.ruum.svc.cluster.local:3128
  APPS=("$T_GW" "$T_EG")
  out="$(probe pod_probe probe2 - -- "${APPS[@]}")"
  check unknown-pod "$out" "$T_GW" closed
  check unknown-pod "$out" "$T_EG" closed
  out="$(probe inside edge app=ruum-edge -- "$T_GW" "$T_EG")"
  check edge "$out" "$T_GW" open
  check edge "$out" "$T_EG" closed
  out="$(probe inside ruum app=ruum-server -- "$T_GW" "$T_EG")"
  check ruum-server "$out" "$T_GW" closed
  check ruum-server "$out" "$T_EG" closed
  # The control port of the egress proxy (card EGRESS-1), when the release has it: only
  # ruum-server reaches it, by the headless Service (the pod's own address). The sandbox's and the
  # runtime API's refusals follow below.
  T_EGC=ruum-egress-control.ruum.svc.cluster.local:3129
  if ! csvc="$(kread kubectl -n ruum get service ruum-egress-control --ignore-not-found -o name)"; then
    echo "INFRA the egress control port: cannot read the Service ruum/ruum-egress-control: $(kread_err)"; infra=1
    csvc=""
  elif [[ -z "$csvc" ]]; then
    echo "SKIP the egress control port: no Service ruum/ruum-egress-control (egress.control false)"
  else
    out="$(probe inside ruum app=ruum-server -- "$T_EGC")"
    check ruum-server "$out" "$T_EGC" open
    out="$(probe pod_probe probe5 - -- "$T_EGC")"
    check unknown-pod "$out" "$T_EGC" closed
    out="$(probe inside edge app=ruum-edge -- "$T_EGC")"
    check edge "$out" "$T_EGC" closed
    out="$(probe inside ruum app=ruum-gateway -- "$T_EGC")"
    check gateway "$out" "$T_EGC" closed
    if S_EGC="$(kread --nonempty kubectl -n ruum get pods -l app=ruum-egress --field-selector=status.phase=Running -o jsonpath='{.items[0].status.podIP}')"; then
      # The proxy port of the same pod is the positive control: the sandbox reaches that pod.
      out="$(probe sandbox_probe sandbox-probe-egc -- "$S_EGC:3128" "$S_EGC:3129")"
      check sandbox "$out" "$S_EGC:3128" open
      check sandbox "$out" "$S_EGC:3129" closed
    else
      echo "INFRA the egress control port: cannot read the address of a ruum-egress pod: $(kread_err)"; infra=1
    fi
  fi
  # The gateway has an egress policy: the core's internal listener and Postgres, nothing else here.
  out="$(probe inside ruum app=ruum-gateway -- "${ALL[@]}" "$T_EG")"
  check gateway "$out" "$T_SERVER_INT" open
  check gateway "$out" "$T_PG" open
  check gateway "$out" "$T_SERVER" closed
  check gateway "$out" "$T_SPICE_HTTP" closed
  check gateway "$out" "$T_MAIL" closed
  check gateway "$out" "$T_MAIL_UI" closed
  check gateway "$out" "$T_ZITADEL" closed
  check gateway "$out" "$T_EG" closed
  # A sandbox: a pod of the runtime class gvisor in ruum-apps. It has no DNS, so the targets are
  # Service addresses. The egress proxy is the positive control: open there, closed elsewhere.
  # An address that cannot be read stays empty: `check` then says "not checked".
  ip() { kread --nonempty kubectl -n "$1" get service "$2" -o jsonpath='{.spec.clusterIP}'; }
  pod_ip() { kread --nonempty kubectl -n ruum get pods -l "app=$1" --field-selector=status.phase=Running -o jsonpath='{.items[0].status.podIP}'; }
  S_EG="$(ip ruum ruum-egress):3128" S_GW="$(ip ruum ruum-gateway):8494" S_SRV="$(ip ruum ruum-server):8491"
  S_INT="$(ip ruum ruum-server-internal):8493" S_PG="$(ip data pg-rw):5432" S_SPICE="$(ip authz spicedb):8443"
  S_DNS="$(ip kube-system kube-dns):53" S_META=169.254.169.254:80 S_NET=1.1.1.1:443
  SB=("$S_EG" "$S_GW" "$S_SRV" "$S_INT" "$S_PG" "$S_SPICE" "$S_DNS" "$S_META" "$S_NET")
  out="$(probe sandbox_probe sandbox-probe -- "${SB[@]}")"
  check sandbox "$out" "$S_EG" open
  for t in "$S_GW" "$S_SRV" "$S_INT" "$S_PG" "$S_SPICE" "$S_DNS" "$S_META" "$S_NET"; do check sandbox "$out" "$t" closed; done
  # 4b. The runtime API (card RT-DEPLOY, backlog T-272), required with the app runtime: the
  # sandboxes reach it (ruum.internal, the Service's port 80 to the pod's 8495) and never the
  # core's internal listener (8493: its Service and a server pod's own address); the runtime API
  # reaches that listener and nothing else of the platform; nobody else reaches the runtime API.
  if ! rsvc="$(kubectl -n ruum get service ruum-runtime-api --ignore-not-found -o name 2>&1)"; then
    echo "FAIL the runtime API: cannot read the Service ruum/ruum-runtime-api: $rsvc"; unrun=1
  elif [[ -z "$rsvc" ]]; then
    # The app runtime runs (this branch): its runtime API must too (Kimi review 1 of RT-DEPLOY).
    echo "FAIL the runtime API: no Service ruum/ruum-runtime-api while the app runtime runs (runtimeApi.enabled false or a broken deploy)"; fail=1
  elif ! rel="$(kread kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.runtimeApi}')"; then
    echo "FAIL the runtime API: not checked: cannot read the ConfigMap ruum/ruum-release: $(kread_err)"; unrun=1
  elif [[ -z "${rel//[[:space:]]/}" ]]; then
    # Review of RT-DEPLOY, 1: a release whose ruum-gateway image holds no runtime API (from
    # before card RT-DEPLOY, after a rollback to it) runs only its Service.
    echo "FAIL the runtime API: the live release runs none (ruum-release records no runtime API image: a release from before card RT-DEPLOY, expected after a rollback to it, not a broken deploy)"; fail=1
  elif ! rt="$(kread kubectl -n ruum get pods -l app=ruum-runtime-api --field-selector=status.phase=Running -o name)"; then
    echo "FAIL the runtime API: not checked: cannot read its pods: $(kread_err)"; unrun=1
  elif [[ -z "${rt//[[:space:]]/}" ]]; then
    echo "FAIL the runtime API: its Service has no running pod"; fail=1
  else
    T_RT=ruum-runtime-api.ruum.svc.cluster.local:80
    S_RT="$(ip ruum ruum-runtime-api):80"
    S_SRV_POD="$(pod_ip ruum-server):8493"
    S_RT_POD="$(pod_ip ruum-runtime-api):8495"
    out="$(probe sandbox_probe sandbox-probe-rt -- "$S_RT" "$S_RT_POD" "$S_INT" "$S_SRV_POD" "$S_GW")"
    check sandbox "$out" "$S_RT" open
    check sandbox "$out" "$S_RT_POD" open
    for t in "$S_INT" "$S_SRV_POD" "$S_GW"; do check sandbox "$out" "$t" closed; done
    out="$(probe pod_probe probe3 - -- "$T_RT")"
    check unknown-pod "$out" "$T_RT" closed
    out="$(probe inside edge app=ruum-edge -- "$T_RT")"
    check edge "$out" "$T_RT" closed
    out="$(probe inside ruum app=ruum-gateway -- "$T_RT")"
    check gateway "$out" "$T_RT" closed
    out="$(probe inside ruum app=ruum-runtime-api -- "$T_SERVER_INT" "$T_PG" "$T_SERVER" "$T_SPICE_HTTP" "$T_MAIL" "$T_MAIL_UI" "$T_ZITADEL" "$T_EG" "$T_GW" "$S_NET")"
    check runtime-api "$out" "$T_SERVER_INT" open
    for t in "$T_PG" "$T_SERVER" "$T_SPICE_HTTP" "$T_MAIL" "$T_MAIL_UI" "$T_ZITADEL" "$T_EG" "$T_GW" "$S_NET"; do check runtime-api "$out" "$t" closed; done
    # 4c. The core's peer/tenant listener (card RT-SEC, backlog T-275): the one internal route
    # without a token, on its own port 8496. Only the runtime API reaches it: the edge, the
    # gateway and a sandbox are refused, by its Service and by a server pod's own address (the
    # policy is on the pod's port, so the Service is no way around it).
    if ! psvc="$(kubectl -n ruum get service ruum-server-peer-tenant --ignore-not-found -o name 2>&1)"; then
      echo "FAIL the peer tenant listener: cannot read the Service ruum/ruum-server-peer-tenant: $psvc"; unrun=1
    elif [[ -z "$psvc" ]]; then
      echo "FAIL the peer tenant listener: no Service ruum/ruum-server-peer-tenant (a release from before card RT-SEC, expected after a rollback to it, not a broken deploy)"; fail=1
    else
      T_PEER=ruum-server-peer-tenant.ruum.svc.cluster.local:8496
      S_PEER="$(ip ruum ruum-server-peer-tenant):8496"
      S_PEER_POD="${S_SRV_POD%:*}:8496"
      out="$(probe inside ruum app=ruum-runtime-api -- "$T_PEER" "$S_PEER_POD")"
      check runtime-api "$out" "$T_PEER" open
      check runtime-api "$out" "$S_PEER_POD" open
      out="$(probe inside edge app=ruum-edge -- "$T_PEER" "$S_PEER_POD")"
      check edge "$out" "$T_PEER" closed
      check edge "$out" "$S_PEER_POD" closed
      out="$(probe inside ruum app=ruum-gateway -- "$T_PEER" "$S_PEER_POD")"
      check gateway "$out" "$T_PEER" closed
      check gateway "$out" "$S_PEER_POD" closed
      out="$(probe sandbox_probe sandbox-probe-peer -- "$S_PEER" "$S_PEER_POD")"
      check sandbox "$out" "$S_PEER" closed
      check sandbox "$out" "$S_PEER_POD" closed
      out="$(probe pod_probe probe4 - -- "$T_PEER")"
      check unknown-pod "$out" "$T_PEER" closed
    fi
  fi
fi

# 5. The cluster registry (card I6-13), when the platform has it: only ruum-server and the nodes
# (registry-clients: the node subnet and each node's flannel.1 address) reach it. An unknown pod
# on every node (also the registry's own) finds it closed; so do the edge and a sandbox.
# ruum-server is the positive control of the pod rule; each node's containerd pulling the node22
# base image (talosctl, through the admin tunnel) is the positive control of the node rule.
# The node addresses are the node's: only host-network pods share them, and Pod Security forbids
# those everywhere but in kube-system and local-path-storage (checked here).
NODE22_BASE=registry.ruum.internal:5000/ruum-base/node22@sha256:12f54cafa58d0e96554ae05871e29663ff7241836377dc9a7916449b8adb062c
if ! svc="$(kubectl -n ruum-registry get service ruum-registry --ignore-not-found -o name 2>&1)"; then
  echo "FAIL the cluster registry: cannot read the Service ruum-registry/ruum-registry: $svc"; unrun=1
elif [[ -z "$svc" ]]; then
  echo "SKIP the cluster registry: no Service ruum-registry/ruum-registry (registry.enabled false)"
else
  T_REG="$(kubectl -n ruum-registry get service ruum-registry -o jsonpath='{.spec.clusterIP}'):5000"
  # Every node, read once and checked (ops/node-snapshot.sh): a failed read, an empty list or a
  # node without one InternalIP fails the probe instead of skipping nodes.
  if ! nodes_snap="$(bash "$(dirname "${BASH_SOURCE[0]}")/node-snapshot.sh")"; then
    echo "FAIL the cluster registry: the nodes could not be read, so the per-node paths were not checked"; unrun=1
    nodes_snap=""
  fi
  [[ "$T_REG" =~ ^[0-9.]+:5000$ ]] || { echo "FAIL the cluster registry: odd Service address '$T_REG'"; unrun=1; }
  # The node list comes on fd 3: a command in the loop that reads stdin would eat the rest of the list.
  probed=0
  while read -r node _ <&3; do
    [[ -n "$node" ]] || continue
    probed=$((probed + 1))
    out="$(probe pod_probe "probe-reg-$node" "$node" -- "$T_REG")"
    check "unknown-pod@$node" "$out" "$T_REG" closed
  done 3<<<"$nodes_snap"
  [[ -z "$nodes_snap" || "$probed" == "$(grep -c . <<<"$nodes_snap")" ]] ||
    { echo "FAIL the cluster registry: probed $probed of $(grep -c . <<<"$nodes_snap") nodes"; unrun=1; }
  out="$(probe inside edge app=ruum-edge -- "$T_REG")"
  check edge "$out" "$T_REG" closed
  out="$(probe inside ruum app=ruum-server -- "$T_REG")"
  check ruum-server "$out" "$T_REG" open
  out="$(probe sandbox_probe sandbox-probe-reg -- "$T_REG")"
  check sandbox "$out" "$T_REG" closed
  # No ordinary pod may take the node's addresses: a host-network pod is refused (server-side dry
  # run in the restricted namespace netpol-probe), and only kube-system and local-path-storage
  # enforce less than restricted (no label: the cluster default, restricted).
  if out="$(kubectl -n netpol-probe run probe-hostnet --image=$IMG --restart=Never --dry-run=server \
    --overrides='{"spec":{"hostNetwork":true,"containers":[{"name":"probe-hostnet","image":"'$IMG'"}]}}' 2>&1)"; then
    echo "FAIL a host-network pod is admitted in an ordinary namespace (it would share the node's registry access)"; fail=1
  elif grep -q 'PodSecurity' <<<"$out"; then
    echo "PASS Pod Security refuses a host-network pod in an ordinary namespace"
  else
    echo "FAIL the host-network dry run failed for another reason: $out"; unrun=1
  fi
  if ! weak="$(kubectl get namespaces -o json 2>&1 | jq -r '.items[] | select((.metadata.labels["pod-security.kubernetes.io/enforce"] // "restricted") != "restricted") | .metadata.name' 2>&1)"; then
    echo "FAIL cannot read the namespaces' Pod Security levels: $weak"; unrun=1
  elif [[ "$(grep -vxE 'kube-system|local-path-storage' <<<"$weak" | grep -c .)" != 0 ]]; then
    echo "FAIL namespaces below Pod Security restricted (host-network pods possible): $(grep -vxE 'kube-system|local-path-storage' <<<"$weak" | tr '\n' ' ')"; fail=1
  else
    echo "PASS only kube-system and local-path-storage may run host-network pods (every other namespace enforces restricted)"
  fi
  # The node rule: every node's containerd pulls the base image the builder mirrors (only while
  # the release runs the builder; it mirrors the image at start).
  # A failed read or parse fails; only a release that answers without RUUM_BUILDER=kubernetes
  # skips.
  if ! dep="$(kubectl -n ruum get deployment ruum-server -o json 2>&1)"; then
    echo "FAIL cannot read the live release (deployment ruum/ruum-server): $dep"; unrun=1
  elif ! builder="$(jq -er '.spec.template.spec.containers | if type == "array" then ([.[].env[]? | select(.name == "RUUM_BUILDER") | .value] | first // "") else error("no containers") end' <<<"$dep" 2>&1)"; then
    echo "FAIL cannot read the live release's settings: $builder"; unrun=1
  elif [[ "$builder" != kubernetes ]]; then
    echo "SKIP the nodes' pulls from the registry: the live release runs no Kubernetes builder (no base image to pull)"
  else
    export TALOSCONFIG="${TALOSCONFIG:-${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}/talosconfig}"
    [[ -n "$nodes_snap" ]] || { echo "FAIL the nodes' pulls from the registry: no node snapshot"; unrun=1; }
    while read -r node ip <&3; do
      [[ -n "$node" ]] || continue
      if out="$(talosctl -n "$ip" image pull "$NODE22_BASE" 2>&1 </dev/null)"; then
        echo "PASS node $node ($ip) pulls from the registry (containerd mirror, ruum-pull)"
      else
        echo "FAIL node $node ($ip) cannot pull from the registry: $(tail -n 1 <<<"$out")"; fail=1
      fi
    done 3<<<"$nodes_snap"
  fi
fi

# 5b. The data cluster of customers and its pooler (card DATA-STG).
# shellcheck source=netpol-data.sh
. "$(dirname "${BASH_SOURCE[0]}")/netpol-data.sh"

# 6. What sandboxes and build pods never reach: the nodes' own addresses, another sandbox, and from
# a build pod the platform's Services (card SBX-2, finding S-8).
# shellcheck source=netpol-isolation.sh
. "$(dirname "${BASH_SOURCE[0]}")/netpol-isolation.sh"

late_pods
if [[ $fail != 0 && $unrun != 0 ]]; then
  echo "netpol probe: FAILED (a path got a wrong answer, and a check could not run)"
  exit 1
elif [[ $fail != 0 ]]; then
  echo "netpol probe: FAILED (a path got a wrong answer)"
  exit 1
elif [[ $unrun != 0 && $infra != 0 ]]; then
  echo "netpol probe: FAILED (a check could not run, and some paths had no answer)"
  exit 3
elif [[ $unrun != 0 ]]; then
  echo "netpol probe: FAILED (a check could not run)"
  exit 3
elif [[ $infra != 0 ]]; then
  echo "netpol probe: INCOMPLETE (no wrong answer, but some paths had no answer: an infrastructure error; run it again)"
  exit 2
fi
echo "netpol probe: all paths as expected"
