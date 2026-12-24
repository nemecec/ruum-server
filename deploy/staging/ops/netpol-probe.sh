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
# only carries its output). Exit 1 on any FAIL (a wrong answer), else 2 on any INFRA line, else 0.
# A bad NETPOL_PROBE_* setting exits 64 (a usage error, not the infrastructure).
# The probe pods have fixed names: a pod of the same name that a dropped tunnel left behind is
# deleted, and read as gone, before each try makes it again (card OPS-8, ops/kube-read.sh
# pod_gone); a leftover that cannot be removed leaves that try without an answer.
# Not read-only: it creates the namespace netpol-probe (deleted on exit), a short sandbox pod in
# ruum-apps, and adds an ephemeral container to one ruum-server pod, one edge pod and one gateway
# pod (Kubernetes keeps finished ephemeral
# containers in the pod spec until the pod is replaced; they use no resources).
# The expected paths follow charts/platform/templates/networkpolicies.yaml; change both together.
set -uo pipefail
IMG=busybox:1.37.0
fail=0
infra=0
TRIES="${NETPOL_PROBE_TRIES:-3}"
PAUSE="${NETPOL_PROBE_PAUSE:-5}"
[[ "$TRIES" =~ ^[1-9][0-9]?$ ]] || { echo "netpol probe: NETPOL_PROBE_TRIES must be 1-99"; exit 64; }
[[ "$PAUSE" =~ ^[0-9]+$ ]] || { echo "netpol probe: NETPOL_PROBE_PAUSE must be a number"; exit 64; }
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
trap kread_cleanup EXIT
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

# The marker line `probe` prints before the output of each try. It has more than two fields, so it
# is never an answer.
TRY_MARK="--- netpol-probe try"

# probe <function> <args...> -- <targets...>: runs `<function> <args...> <targets...>` and prints
# the output of every try, each after a marker line "$TRY_MARK <n>"; runs it again (at most TRIES
# times in all) while a target has no answer in any try. The outputs of all tries are kept, so a
# wrong answer of a broken try is not lost. Each function cleans up what a broken earlier try left
# behind.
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
    if ((i < TRIES)); then
      echo "RETRY $fn ${args[*]-}: $missing of ${#targets[@]} paths without an answer (try $i of $TRIES): $(last_error "$one")" >&2
      sleep "$PAUSE"
    fi
  done
  printf '%s' "$out"
}

# last_error <output>: the last line of the output that is neither an answer nor a try marker (a
# kubectl or tunnel error), or a note that the probe printed nothing else.
last_error() {
  local e
  e="$(awk -v m="$TRY_MARK" '!(NF == 2 && ($2 == "open" || $2 == "closed")) && $0 !~ "^" m " [0-9]+$" && NF > 0' <<<"$1" | tail -n 1)"
  printf '%s' "${e:-the probe printed no answer and no error}"
}

# check <who> <output> <target> <want>: FAIL when any try answered other than <want> (a wrong
# answer is never retried away), INFRA when no try answered, else PASS.
check() {
  local all wrong
  all="$(answers "$2" "$3")"
  wrong="$(awk -v w="$4" '$2 != w { printf "%s\x27%s\x27 (try %s)", (n++ ? ", " : ""), $2, $1 }' <<<"$all")"
  if [[ -z "$all" ]]; then
    echo "INFRA $1 -> $3: no answer after $TRIES tries (not a policy result): $(last_error "$2")"; infra=1
  elif [[ -n "$wrong" ]]; then
    echo "FAIL $1 -> $3: got $wrong, want $4"; fail=1
  else echo "PASS $1 -> $3 $4"; fi
}

# pod_probe <name> <node or -> <targets...>: an unknown pod in netpol-probe (on that node, unless
# -) that probes the targets. A pod of the same name that a dropped tunnel left behind goes first.
pod_probe() {
  local name="$1" node="$2" spec
  shift 2
  pod_gone netpol-probe "$name" || { echo "could not remove a leftover probe pod netpol-probe/$name: $(kread_err)"; return 1; }
  spec='{"spec":{'
  [[ "$node" == - ]] || spec+='"nodeName":"'"$node"'",'
  spec+='"securityContext":{"runAsNonRoot":true,"runAsUser":65534,"seccompProfile":{"type":"RuntimeDefault"}},"containers":[{"name":"'"$name"'","image":"'$IMG'","command":["sh","-c","'"$(probe_cmd "$@")"'"],"securityContext":{"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]}}}]}}'
  kubectl -n netpol-probe run "$name" --image=$IMG --restart=Never --rm -i --quiet --overrides="$spec" 2>&1
}

# sandbox_probe <name> <targets...>: a sandbox pod in ruum-apps (sandbox_spec) that probes the
# targets.
sandbox_probe() {
  local name="$1" sb_spec
  shift
  pod_gone ruum-apps "$name" || { echo "could not remove a leftover probe pod ruum-apps/$name: $(kread_err)"; return 1; }
  sb_spec="$(sandbox_spec "$(probe_cmd "$@")")"
  kubectl -n ruum-apps run "$name" --image=$IMG --restart=Never --rm -i --quiet --overrides="$sb_spec" 2>&1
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
  restartPolicy: "Never",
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

# 1. An unknown pod: every platform port is closed to it.
kubectl create namespace netpol-probe >/dev/null
kubectl label namespace netpol-probe pod-security.kubernetes.io/enforce=restricted >/dev/null
trap 'kubectl delete namespace netpol-probe --wait=false >/dev/null 2>&1; kread_cleanup' EXIT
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
if [[ -z "$(kubectl -n ruum get pods -l app=ruum-gateway -o name 2>/dev/null)" ]]; then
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
  ip() { kubectl -n "$1" get service "$2" -o jsonpath='{.spec.clusterIP}'; }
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
    echo "FAIL the runtime API: cannot read the Service ruum/ruum-runtime-api: $rsvc"; fail=1
  elif [[ -z "$rsvc" ]]; then
    # The app runtime runs (this branch): its runtime API must too (Kimi review 1 of RT-DEPLOY).
    echo "FAIL the runtime API: no Service ruum/ruum-runtime-api while the app runtime runs (runtimeApi.enabled false or a broken deploy)"; fail=1
  elif [[ -z "$(kubectl -n ruum get configmap ruum-release -o jsonpath='{.data.runtimeApi}' 2>/dev/null)" ]]; then
    # Review of RT-DEPLOY, 1: a release whose ruum-gateway image holds no runtime API (from
    # before card RT-DEPLOY, after a rollback to it) runs only its Service.
    echo "FAIL the runtime API: the live release runs none (ruum-release records no runtime API image: a release from before card RT-DEPLOY, expected after a rollback to it, not a broken deploy)"; fail=1
  elif [[ -z "$(kubectl -n ruum get pods -l app=ruum-runtime-api --field-selector=status.phase=Running -o name 2>/dev/null)" ]]; then
    echo "FAIL the runtime API: its Service has no running pod"; fail=1
  else
    T_RT=ruum-runtime-api.ruum.svc.cluster.local:80
    S_RT="$(ip ruum ruum-runtime-api):80"
    S_SRV_POD="$(kubectl -n ruum get pods -l app=ruum-server -o jsonpath='{.items[0].status.podIP}'):8493"
    S_RT_POD="$(kubectl -n ruum get pods -l app=ruum-runtime-api -o jsonpath='{.items[0].status.podIP}'):8495"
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
      echo "FAIL the peer tenant listener: cannot read the Service ruum/ruum-server-peer-tenant: $psvc"; fail=1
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
  echo "FAIL the cluster registry: cannot read the Service ruum-registry/ruum-registry: $svc"; fail=1
elif [[ -z "$svc" ]]; then
  echo "SKIP the cluster registry: no Service ruum-registry/ruum-registry (registry.enabled false)"
else
  T_REG="$(kubectl -n ruum-registry get service ruum-registry -o jsonpath='{.spec.clusterIP}'):5000"
  # Every node, read once and checked (ops/node-snapshot.sh): a failed read, an empty list or a
  # node without one InternalIP fails the probe instead of skipping nodes.
  if ! nodes_snap="$(bash "$(dirname "${BASH_SOURCE[0]}")/node-snapshot.sh")"; then
    echo "FAIL the cluster registry: the nodes could not be read, so the per-node paths were not checked"; fail=1
    nodes_snap=""
  fi
  [[ "$T_REG" =~ ^[0-9.]+:5000$ ]] || { echo "FAIL the cluster registry: odd Service address '$T_REG'"; fail=1; }
  # The node list comes on fd 3: kubectl run -i reads stdin and would eat the rest of the list.
  probed=0
  while read -r node _ <&3; do
    [[ -n "$node" ]] || continue
    probed=$((probed + 1))
    out="$(probe pod_probe "probe-reg-$node" "$node" -- "$T_REG")"
    check "unknown-pod@$node" "$out" "$T_REG" closed
  done 3<<<"$nodes_snap"
  [[ -z "$nodes_snap" || "$probed" == "$(grep -c . <<<"$nodes_snap")" ]] ||
    { echo "FAIL the cluster registry: probed $probed of $(grep -c . <<<"$nodes_snap") nodes"; fail=1; }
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
    echo "FAIL the host-network dry run failed for another reason: $out"; fail=1
  fi
  if ! weak="$(kubectl get namespaces -o json 2>&1 | jq -r '.items[] | select((.metadata.labels["pod-security.kubernetes.io/enforce"] // "restricted") != "restricted") | .metadata.name' 2>&1)"; then
    echo "FAIL cannot read the namespaces' Pod Security levels: $weak"; fail=1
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
    echo "FAIL cannot read the live release (deployment ruum/ruum-server): $dep"; fail=1
  elif ! builder="$(jq -er '.spec.template.spec.containers | if type == "array" then ([.[].env[]? | select(.name == "RUUM_BUILDER") | .value] | first // "") else error("no containers") end' <<<"$dep" 2>&1)"; then
    echo "FAIL cannot read the live release's settings: $builder"; fail=1
  elif [[ "$builder" != kubernetes ]]; then
    echo "SKIP the nodes' pulls from the registry: the live release runs no Kubernetes builder (no base image to pull)"
  else
    export TALOSCONFIG="${TALOSCONFIG:-${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}/talosconfig}"
    [[ -n "$nodes_snap" ]] || { echo "FAIL the nodes' pulls from the registry: no node snapshot"; fail=1; }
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

if [[ $fail != 0 ]]; then
  echo "netpol probe: FAILED (a path got a wrong answer)"
  exit 1
elif [[ $infra != 0 ]]; then
  echo "netpol probe: INCOMPLETE (no wrong answer, but some paths had no answer: an infrastructure error; run it again)"
  exit 2
fi
echo "netpol probe: all paths as expected"
