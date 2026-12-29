# shellcheck shell=bash
# shellcheck disable=SC2034 # fail and unrun are netpol-probe.sh's
# Section 6 of ops/netpol-probe.sh (card SBX-2, finding S-8), sourced by it: what the sandboxes and
# the build pods must never reach besides the platform's Services:
# - every node's own addresses: the kubelet (10250), the Kubernetes API (6443, and its Service),
#   the Talos API (50000, 50001) and etcd (2379, 2380). A pod-to-node path is not covered by a
#   policy on a pod, only by the sandboxes' and the builds' own egress policies;
# - another sandbox's pod address, on the same node and on another one (docs/STEP3.md "How an app
#   runs": never each other);
# - from a build pod (ruum-builds has its own policies): the same, and the platform's Services.
# The probes run from a sandbox on two nodes and from a build pod. Positive controls, so that a
# "closed" is the policy's: an unknown pod, whose egress no policy bounds, finds every node port
# open that is open to pods at all; the gateway reaches the other sandbox; the sandboxes and the
# build pod reach the egress proxy, and the build pod the build channel.
# And the policy agent itself (finding S-4): it must run with --fail-open=false, or a sandbox that
# floods the agent's queue gets past every policy.
# And the wait of the sandboxes themselves (card SBX-3): the supervisor of a sandbox asks for the
# app's launch data only when its network policies hold, and says so in the first line of the pod's
# log with the time that it took (crates/ruum-runtime/supervisor/src/policies.rs). Tested with a pod
# that is only the live release's supervisor: an app could print the line itself.
# Uses probe, check, pod_probe, inside, sandbox_spec, run_probe_pod, pod_no_room, IMG, fail, unrun,
# ROOM_WAIT, ROOM_PAUSE and NODE22_BASE of netpol-probe.sh.
# Makes short pods: sandbox-peer (ends itself after 15 minutes when its delete is lost, and is
# deleted and confirmed gone before sandbox-wait-* starts; card OPS-13),
# sandbox-probe-iso-<node> and sandbox-wait-<node> (2 minutes) in ruum-apps and build-probe in ruum-builds.

# iso_cmd <targets...>: a shell line like probe_cmd's that tries all targets at once (a refused
# path takes the whole 3 s of nc's timeout) and prints the answers together at the end: kubectl run
# -i shows only what a pod prints after it attached. It tries them at the container's first moment
# (an answer "<target> open-at-start") and again after that: see the build probe below.
iso_cmd() {
  local s="" first="" t
  for t in "$@"; do
    first+="(nc -z -w 3 ${t%:*} ${t##*:} 2>/dev/null && echo '$t open-at-start') & "
    s+="(if nc -z -w 3 ${t%:*} ${t##*:} 2>/dev/null; then echo '$t open'; else echo '$t closed'; fi) & "
  done
  printf 'first=$( %swait ); out=$( %swait ); sleep 1; echo "$first"; echo "$out"' "$first" "$s"
}

# iso_start <output> <targets...>: which of the targets a probe reached at its first moment.
iso_start() {
  local out="$1"
  shift
  awk '{ sub(/\r$/, "") } NF == 2 && $2 == "open-at-start" { print $1 }' <<<"$out" | sort -u | grep -xF -f <(printf '%s\n' "$@")
}

# iso_sandbox <name> <node> <targets...>: a sandbox pod on that node that probes the targets.
iso_sandbox() {
  local name="$1" node="$2" spec
  shift 2
  spec="$(sandbox_spec "$(iso_cmd "$@")" | jq -c --arg n "$node" '.spec.nodeName = $n')"
  run_probe_pod ruum-apps "$name" sandbox-probe "$node" \
    kubectl -n ruum-apps run "$name" --image="$IMG" --restart=Never --overrides="$spec"
}

# iso_build_spec <targets...>: the pod overrides of a build probe: the shape that the admission
# rules of ruum-builds want (k8s/manifests/builds-admission.yaml): the node22 base image, whose
# Node.js runs the probe.
# The program prints every answer together at the end: kubectl run -i shows only what a pod prints
# after it attached. It tries the targets twice: at its first moment (an answer "<target> open-at-start",
# only a WARNING below) and after 2 s, the answer that counts. Found on staging 2026-12-22 (card
# SBX-2): the policy agent lets a new pod's connections of its first 100 ms or so pass.
# shellcheck disable=SC2016
ISO_BUILD_JS='const net = require("net");
const targets = process.argv.slice(1);
const tried = (answers) => {
  for (const t of targets) {
    const i = t.lastIndexOf(":");
    const s = net.connect({ host: t.slice(0, i), port: Number(t.slice(i + 1)) });
    s.on("connect", () => { answers.set(t, "open"); s.destroy(); });
    s.on("error", () => {});
  }
  return answers;
};
const first = tried(new Map());
setTimeout(() => {
  const answers = tried(new Map());
  setTimeout(() => {
    for (const t of first.keys()) console.log(t + " open-at-start");
    for (const t of targets) console.log(t + " " + (answers.get(t) || "closed"));
    process.exit(0);
  }, 3000);
}, 2000);'
iso_build_spec() {
  jq -cn --arg img "$NODE22_BASE" --arg js "$ISO_BUILD_JS" '{spec: {
    restartPolicy: "Never", runtimeClassName: "gvisor", serviceAccountName: "ruum-build",
    automountServiceAccountToken: false, enableServiceLinks: false, activeDeadlineSeconds: 120,
    dnsPolicy: "None", dnsConfig: { nameservers: ["127.0.0.1"] },
    securityContext: { runAsNonRoot: true, runAsUser: 10001, runAsGroup: 10001, seccompProfile: { type: "RuntimeDefault" } },
    containers: [{
      name: "build-probe", image: $img, command: (["node", "-e", $js] + $ARGS.positional),
      resources: { requests: { cpu: "50m", memory: "128Mi" }, limits: { cpu: "500m", memory: "256Mi" } },
      securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } }
    }]
  }}' --args "$@"
}
iso_build() {
  local name="$1"
  shift
  run_probe_pod ruum-builds "$name" build-probe - \
    kubectl -n ruum-builds run "$name" --image="$NODE22_BASE" --restart=Never --overrides="$(iso_build_spec "$@")"
}

# iso_peer <node>: a sandbox on that node that listens on 8080, and prints its address.
# Exit 0 on ready (prints podIP); 3 when the node had no room to the end (reason in $KREAD_ERR);
# 1 on another error (detail in $KREAD_ERR).
iso_peer() {
  local node="$1" spec began now waited=0 why="" pod_json i state room_wait="${ROOM_WAIT:-240}" room_pause="${ROOM_PAUSE:-15}"
  spec="$(sandbox_spec 'while :; do nc -l -p 8080 </dev/null >/dev/null 2>&1; done' |
    jq -c --arg n "$node" '.spec.nodeName = $n | .spec.activeDeadlineSeconds = 900 | .spec.terminationGracePeriodSeconds = 0')"
  began="$(date +%s)"
  while :; do
    pod_gone ruum-apps sandbox-peer || return 1
    if ! kubectl -n ruum-apps run sandbox-peer --image="$IMG" --restart=Never --overrides="$spec" >/dev/null 2>"$KREAD_ERR" </dev/null; then
      pod_gone ruum-apps sandbox-peer >/dev/null 2>&1 || true
      return 1
    fi
    why=""
    for ((i = 1; i <= 45; i++)); do
      if pod_json="$(kubectl -n ruum-apps get pod sandbox-peer -o json 2>"$KREAD_ERR")" && [[ -n "${pod_json//[[:space:]]/}" ]]; then
        why="$(pod_no_room "$pod_json")"
        [[ -z "$why" ]] || break
        state="$(jq -r '"\(.status.phase // "") \([.status.conditions[]? | select(.type == "Ready") | .status] | first // "")"' <<<"$pod_json" 2>/dev/null)"
        case "$state" in
          *" True"*)
            kread --nonempty kubectl -n ruum-apps get pod sandbox-peer -o jsonpath='{.status.podIP}'
            return
            ;;
          Succeeded* | Failed*)
            printf 'pod ruum-apps/sandbox-peer ended (%s)\n' "${state%% *}" >"$KREAD_ERR"
            pod_gone ruum-apps sandbox-peer >/dev/null 2>&1 || true
            return 1
            ;;
        esac
      fi
      ((i < 45)) && sleep "${KUBE_POLL:-2}"
    done
    if [[ -n "$why" ]]; then
      pod_gone ruum-apps sandbox-peer >/dev/null 2>&1 || true
      now="$(date +%s)"
      if ((now - began < room_wait && waited < room_wait)); then
        echo "WAIT ruum-apps/sandbox-peer: waiting for room on $node ($why); trying again in ${room_pause}s (at most ${room_wait}s in all)" >&4
        sleep "$room_pause"
        waited=$((waited + room_pause))
        continue
      fi
      printf '%s\n' "$why" >"$KREAD_ERR"
      return 3
    fi
    pod_gone ruum-apps sandbox-peer >/dev/null 2>&1 || true
    return 1
  done
}

# iso_ip <namespace> <service>: the Service's address, or a failure line and nothing.
iso_ip() { kread --nonempty kubectl -n "$1" get service "$2" -o jsonpath='{.spec.clusterIP}'; }

# iso_wait <node> <image> <listener ip:port>: a sandbox on that node that is only the live release's
# supervisor, started as in a real sandbox, but with an identity file that does not exist: after its
# wait it never sends a request. No code of an app is in the pod, so nobody else writes its log.
# Keeps the real sandbox shape (requests, runtimeClassName, policies); when the node has no room
# (OutOfcpu, OutOfmemory, Unschedulable), deletes the pod and tries again after a wait (card OPS-13).
iso_wait() {
  local node="$1" name="sandbox-wait-$1" spec line="" i began now waited=0 why="" pod_json phase err=""
  local room_wait="${ROOM_WAIT:-240}" room_pause="${ROOM_PAUSE:-15}"
  spec="$(sandbox_spec true | jq -c --arg n "$node" --arg i "$2" --arg u "http://$3" '.spec.nodeName = $n
    | .spec.activeDeadlineSeconds = 120 | .spec.terminationGracePeriodSeconds = 0
    | .spec.containers[0] += {image: $i, command: ["/ruum-supervisor", "run", "--launch-url", $u, "--identity-file", "/ruum/id/none", "--token-file", "/ruum/none"],
        resources: {requests: {cpu: "250m", memory: "32Mi"}, limits: {cpu: "250m", memory: "32Mi"}}}')"
  began="$(date +%s)"
  while :; do
    if ! pod_gone ruum-apps "$name"; then
      echo "FAIL the wait of a sandbox@$node: a leftover pod ruum-apps/$name could not be removed: $(kread_err)"; unrun=1
      return
    fi
    if ! kubectl -n ruum-apps run "$name" --image="$2" --restart=Never --overrides="$spec" >/dev/null 2>"$KREAD_ERR" </dev/null; then
      echo "FAIL the wait of a sandbox@$node: its pod was not made: $(kread_err)"; unrun=1
      # The API server can have made it although the answer was lost.
      pod_gone ruum-apps "$name" || true
      return
    fi
    line="" why=""
    # The start of the pod (an image to pull) and at most 10 s of the wait.
    for ((i = 0; i < 30; i++)); do
      line="$(kubectl -n ruum-apps logs "$name" -c sandbox-probe 2>"$KREAD_ERR" | head -n 1)"
      [[ -z "$line" ]] || break
      if pod_json="$(kubectl -n ruum-apps get pod "$name" -o json 2>/dev/null)" && [[ -n "${pod_json//[[:space:]]/}" ]]; then
        why="$(pod_no_room "$pod_json")"
        [[ -z "$why" ]] || break
        phase="$(jq -r '.status.phase // ""' <<<"$pod_json" 2>/dev/null)"
        if [[ "$phase" == Succeeded || "$phase" == Failed ]]; then
          # One last log read in case the pod ended right after the check above.
          line="$(kubectl -n ruum-apps logs "$name" -c sandbox-probe 2>"$KREAD_ERR" | head -n 1)"
          break
        fi
      fi
      sleep "${KUBE_POLL:-2}"
    done
    err="$(kread_err)"
    pod_gone ruum-apps "$name" || echo "WARNING ruum-apps/$name: could not confirm the finished probe pod is gone: $(kread_err)" >&4
    if [[ -n "$why" ]]; then
      now="$(date +%s)"
      if ((now - began < room_wait && waited < room_wait)); then
        echo "WAIT ruum-apps/$name: waiting for room on $node ($why); trying again in ${room_pause}s (at most ${room_wait}s in all)" >&4
        sleep "$room_pause"
        waited=$((waited + room_pause))
        continue
      fi
      echo "FAIL the wait of a sandbox@$node: not checked: no room on $node ($why)"; unrun=1
      return
    fi
    break
  done
  if [[ "$line" =~ ^ruum-supervisor:\ the\ network\ policies\ hold\ after\ [0-9]+\ ms ]]; then
    echo "PASS the wait of a sandbox@$node: ${line#ruum-supervisor: }"
  elif [[ -n "$line" ]]; then
    echo "FAIL the wait of a sandbox@$node: $line"; fail=1
  else
    echo "FAIL the wait of a sandbox@$node: the supervisor of the live release says nothing about the network policies (a release from before card SBX-3, or a pod that did not start): $err"; fail=1
  fi
}

# iso_waits <nodes...>: iso_wait on each node, while the release runs the Kubernetes driver.
iso_waits() {
  local dep image listener n
  if ! dep="$(kread --nonempty kubectl -n ruum get deployment ruum-server -o json)" ||
    ! image="$(jq -er '[.spec.template.spec.containers[].env[]? | select(.name == "RUUM_KUBE_SUPERVISOR_IMAGE") | .value] | first // ""' <<<"$dep" 2>&1)"; then
    echo "FAIL the wait of the sandboxes: cannot read the live release (deployment ruum/ruum-server): $(kread_err)"; unrun=1
    return
  fi
  if [[ -z "$image" ]]; then
    echo "SKIP the wait of the sandboxes: the live release does not run the Kubernetes driver"
    return
  fi
  if ! listener="$(iso_ip ruum ruum-supervisor)"; then
    echo "FAIL the wait of the sandboxes: cannot read the Service ruum-supervisor: $(kread_err)"; unrun=1
    return
  fi
  for n in "$@"; do iso_wait "$n" "$image" "$listener:8091"; done
}

isolation() {
  local snap out t n nodes=() ips=() node_t=() closed=() ctl builder dep peer="" api eg srv v rc
  if [[ -z "$(kubectl -n ruum get pods -l app=ruum-gateway -o name 2>/dev/null)" ]]; then
    echo "SKIP the isolation of sandboxes and builds: no ruum-gateway pod (a release without the app runtime)"
    return
  fi
  if ! snap="$(bash "$(dirname "${BASH_SOURCE[0]}")/node-snapshot.sh")"; then
    echo "FAIL the isolation of sandboxes and builds: the nodes could not be read, so nothing was checked"; unrun=1
    return
  fi
  while read -r n t; do nodes+=("$n"); ips+=("$t"); done <<<"$snap"
  if ((${#nodes[@]} < 2)); then
    echo "FAIL the isolation of sandboxes: one node only, so no path to another node was checked"; unrun=1
    return
  fi
  for t in "${ips[@]}"; do
    for n in 10250 6443 50000 50001 2379 2380; do node_t+=("$t:$n"); done
  done
  # The Services the build pod must not reach, and the addresses of the controls.
  local -A a=()
  for v in "api default kubernetes 443" "eg ruum ruum-egress 3128" "gw ruum ruum-gateway 8494" "srv ruum ruum-server 8491" \
    "int ruum ruum-server-internal 8493" "rt ruum ruum-runtime-api 80" "pg data pg-rw 5432" "spice authz spicedb 8443" \
    "dns kube-system kube-dns 53" "reg ruum-registry ruum-registry 5000"; do
    read -r n t out ctl <<<"$v"
    if ! t="$(iso_ip "$t" "$out")"; then
      echo "FAIL the isolation of sandboxes and builds: cannot read the Service $out: $(kread_err)"; unrun=1
      return
    fi
    a[$n]="$t:$ctl"
  done
  if ! srv="$(kread --nonempty kubectl -n ruum get pods -l app=ruum-server --field-selector=status.phase=Running -o jsonpath='{.items[0].status.podIP}')"; then
    echo "FAIL the isolation of sandboxes and builds: cannot read a server pod's address: $(kread_err)"; unrun=1
    return
  fi
  api="${a[api]}" eg="${a[eg]}"

  # The running agent of every node, not the DaemonSet's template: a rollout that hangs leaves old
  # agents. An agent that ends or is not ready does not count.
  if ! t="$(kread --nonempty kubectl -n kube-system get pods -l app=kube-network-policies -o json)" ||
    ! t="$(jq -r '.items[] | select(.metadata.deletionTimestamp == null)
      | select(any(.status.conditions[]?; .type == "Ready" and .status == "True"))
      | "\(.spec.nodeName) \(if (.spec.containers[0].args // []) | index("--fail-open=false") then "closed" else "open" end)"' <<<"$t" 2>"$KREAD_ERR")"; then
    echo "FAIL the policy agent: cannot read its pods (kube-system, app=kube-network-policies): $(kread_err)"; unrun=1
  else
    for n in "${nodes[@]}"; do
      v="$(awk -v n="$n" '$1 == n { print $2 }' <<<"$t" | sort -u | tr '\n' ' ')"
      case "$v" in
        "closed ") echo "PASS the policy agent of $n drops what it cannot check (--fail-open=false)" ;;
        "") echo "FAIL the policy agent of $n: no ready agent runs there"; fail=1 ;;
        *) echo "FAIL the policy agent of $n lets packets pass when its queue is full (no --fail-open=false: k8s/manifests/kube-network-policies.yaml, applied by k8s/apply.sh)"; fail=1 ;;
      esac
    done
  fi

  # The control of the node ports: they listen, and a pod without an egress policy reaches them.
  out="$(probe pod_probe probe-iso "${nodes[0]}" -- "${node_t[@]}" "$api")"
  for t in "${node_t[@]}" "$api"; do check "unknown-pod (control)" "$out" "$t" open; done

  rc=0
  peer="$(iso_peer "${nodes[0]}")" || rc=$?
  if [[ $rc == 3 ]]; then
    echo "FAIL the isolation of sandboxes: not checked: no room on ${nodes[0]} ($(kread_err))"; unrun=1
    peer=""
  elif [[ $rc != 0 ]]; then
    echo "FAIL the isolation of sandboxes: the other sandbox (ruum-apps/sandbox-peer) did not start: $(kread_err)"; unrun=1
    peer=""
  else
    peer="$peer:8080"
    out="$(probe inside ruum app=ruum-gateway -- "$peer")"
    check "gateway (control)" "$out" "$peer" open
  fi
  closed=("${node_t[@]}" "$api" "$srv:8092")
  [[ -z "$peer" ]] || closed+=("$peer")
  # A sandbox on the other sandbox's node and one on another node.
  for n in "${nodes[0]}" "${nodes[1]}"; do
    out="$(probe iso_sandbox "sandbox-probe-iso-$n" "$n" -- "$eg" "${closed[@]}")"
    check "sandbox@$n" "$out" "$eg" open
    for t in "${closed[@]}"; do check "sandbox@$n" "$out" "$t" closed; done
    # This pod has no wait: it tries from its container's start (after the init container), where a
    # sandbox runs its supervisor, which starts the app only once the policies hold. So a path that
    # is open only then shows the known window that the wait covers, and is a WARNING, as for the
    # build pod below. The proof is iso_wait, which stays strict (decision of run 46, P-266).
    v="$(iso_start "$out" "${closed[@]}" | tr '\n' ' ')"
    if [[ -n "$v" ]]; then
      echo "WARNING sandbox@$n: refused paths were open in the container's first moment, before the policy agent knew the pod: $v(known; a sandbox starts no app until they are closed, see \"the wait of a sandbox\"; not in this probe's result)"
    fi
  done

  # A build pod, while the release runs the builder (it mirrors the base image). Runs before
  # iso_waits while sandbox-peer is still up so the build pod checks the path to it too.
  if ! dep="$(kread --nonempty kubectl -n ruum get deployment ruum-server -o json)" ||
    ! builder="$(jq -er '[.spec.template.spec.containers[].env[]? | select(.name == "RUUM_BUILDER") | .value] | first // ""' <<<"$dep" 2>&1)"; then
    echo "FAIL the isolation of builds: cannot read the live release (deployment ruum/ruum-server): $(kread_err)"; unrun=1
  elif [[ "$builder" != kubernetes ]]; then
    echo "SKIP the isolation of builds: the live release runs no Kubernetes builder"
  else
    closed=("${node_t[@]}" "$api" "${a[gw]}" "${a[srv]}" "${a[int]}" "${a[rt]}" "${a[pg]}" "${a[spice]}" "${a[dns]}" "${a[reg]}"
      "$srv:8091" "$srv:8493" 169.254.169.254:80 1.1.1.1:443)
    [[ -z "$peer" ]] || closed+=("$peer")
    out="$(probe iso_build build-probe -- "$eg" "$srv:8092" "${closed[@]}")"
    check build-pod "$out" "$eg" open
    check build-pod "$out" "$srv:8092" open
    for t in "${closed[@]}"; do check build-pod "$out" "$t" closed; done
    # Known and open (card SBX-2, N-1): the policy agent learns a new pod's address up to 100 ms
    # after the pod starts, and lets its packets pass until then. This probe pod does not wait; the
    # real build program does: it fetches and runs nothing until the Kubernetes API and its node are
    # silent while the build channel answers, three times in a row (BUILD_SCRIPT, crates/ruum-runtime/src/builder/kube.rs), and fails
    # the build when that takes over 30 s. So this does not fail the release.
    n="$(iso_start "$out" "${closed[@]}" | grep -c .)"
    [[ "$n" == 0 ]] || echo "WARNING build-pod: $n refused paths were open in the pod's first moment, before the policy agent knew the pod (known, card SBX-2 N-1; a build runs no code until they are closed; not in this probe's result)"
  fi

  # Remove sandbox-peer and wait until it is gone before iso_waits starts (card OPS-13): every
  # earlier probe pod on the nodes is gone before sandbox-wait-* asks for its node's CPU.
  pod_gone ruum-apps sandbox-peer || echo "WARNING ruum-apps/sandbox-peer: could not confirm the peer sandbox is gone before the wait check: $(kread_err)" >&4
  iso_waits "${nodes[0]}" "${nodes[1]}"
}
isolation
