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
# open that is open to pods at all; the gateway reaches the other sandbox before the probes that
# find it closed, and still after the last of them (iso_peer_lives); the sandboxes and the build pod
# reach the egress proxy, and the build pod the build channel.
# And the policy agent itself (finding S-4): it must run with --fail-open=false, or a sandbox that
# floods the agent's queue gets past every policy.
# And the wait of the sandboxes themselves (card SBX-3): the supervisor of a sandbox asks for the
# app's launch data only when its network policies hold, and says so in the first line of the pod's
# log with the time that it took (crates/ruum-runtime/supervisor/src/policies.rs). Tested with a pod
# that is only the live release's supervisor: an app could print the line itself.
# Uses probe, check, pod_probe, inside, sandbox_spec, run_probe_pod, make_pod, drop_pod, pod_no_room,
# room_again, answers, last_error, IMG, fail, unrun, ROOM_WAIT and NODE22_BASE of netpol-probe.sh.
# Makes short pods: sandbox-peer (ends itself when its delete is lost),
# sandbox-probe-iso-<node> and sandbox-wait-<node> (2 minutes) in ruum-apps and build-probe in ruum-builds.

# iso_cmd <targets...>: a shell line like probe_cmd's that tries all targets at once (a refused
# path takes the whole 3 s of nc's timeout) and prints the answers together at the end. It tries them at the container's first moment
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
  run_probe_pod ruum-apps "$name" sandbox-probe "$node" --image="$IMG" --overrides="$spec"
}

# iso_build_spec <targets...>: the pod overrides of a build probe: the shape that the admission
# rules of ruum-builds want (k8s/manifests/builds-admission.yaml): the node22 base image, whose
# Node.js runs the probe.
# The program prints every answer together at the end. It tries the targets twice: at its first moment (an answer "<target> open-at-start",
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
  run_probe_pod ruum-builds "$name" build-probe - --image="$NODE22_BASE" --overrides="$(iso_build_spec "$@")"
}

# iso_peer <node>: a sandbox on that node that listens on 8080, and prints "<its address> <its uid>".
# Exit 3 when the node had no room to the end, 1 on another error; the reason is in $KREAD_ERR. Its
# deadline leaves time for the probes that find it closed, also when they hang or wait for room. The
# deadline is no proof that it lived: iso_peer_lives is. The one listener is the container's main
# process and never stops listening between connections: when it ends, the pod ends.
iso_peer() {
  local node="$1" spec json why err state i
  spec="$(sandbox_spec 'exec nc -lk -p 8080 -e true' |
    jq -c --arg n "$node" --argjson d "$((1800 + ROOM_WAIT))" '.spec.nodeName = $n | .spec.activeDeadlineSeconds = $d | .spec.terminationGracePeriodSeconds = 0')"
  while :; do
    pod_gone ruum-apps sandbox-peer || return 1
    make_pod ruum-apps sandbox-peer --image="$IMG" --overrides="$spec" || { drop_pod ruum-apps sandbox-peer; return 1; }
    why="" err=""
    for ((i = 1; i <= 45; i++)); do
      if json="$(kread --nonempty kubectl -n ruum-apps get pod sandbox-peer -o json)"; then
        why="$(pod_no_room "$json")"
        [[ -z "$why" ]] || break
        state="$(jq -r '"\(.status.phase // "") \([.status.conditions[]? | select(.type == "Ready") | .status] | first // "")"' <<<"$json" 2>/dev/null)"
        err="the pod is not ready (phase ${state%% *})"
        case "$state" in
          *" True") jq -er 'select(.status.podIP and .metadata.uid) | "\(.status.podIP) \(.metadata.uid)"' <<<"$json" 2>/dev/null && return
            err="the pod is ready but has no address or uid" ;;
          Succeeded* | Failed*) break ;;
        esac
      else
        err="$(kread_err)"
      fi
      ((i < 45)) && sleep "$KUBE_POLL"
    done
    drop_pod ruum-apps sandbox-peer
    [[ -n "$why" ]] || { printf '%s\n' "$err" >"$KREAD_ERR"; return 1; }
    room_again ruum-apps/sandbox-peer "$node" "$why" && continue
    printf '%s\n' "$why" >"$KREAD_ERR"
    return 3
  done
}

# iso_peer_lives <ip:port> <uid>: whether the other sandbox listened during all the probes since
# iso_peer: the gateway still reaches it, and after that the pod of that address is still the same one
# and ready. The listener is its main process and its container never restarts (restartPolicy Never),
# so a listener that ended in between, for any reason, stays ended. A dead one looks closed. The reason of a no is in $KREAD_ERR.
iso_peer_lives() {
  local out got json state
  out="$(probe inside ruum app=ruum-gateway -- "$1")"
  got="$(answers "$out" "$1" | awk '{ print $2 }' | sort -u)"
  if [[ -z "$got" ]]; then
    echo "the gateway's probe gave no answer: $(last_error "$out")" >"$KREAD_ERR"
    return 1
  fi
  json="$(kread --nonempty kubectl -n ruum-apps get pod sandbox-peer -o json)" || return 1
  state="$(jq -r --arg u "$2" 'if .metadata.uid != $u then "it is another pod now"
    elif .status.phase == "Running" and any(.status.conditions[]?; .type == "Ready" and .status == "True") then "ready"
    else "phase \(.status.phase // "unknown")\(if .status.reason then ", \(.status.reason)" else "" end)" end' <<<"$json" 2>/dev/null)"
  [[ "$state" != ready || "$got" != open ]] || return 0
  if [[ "$state" == ready ]]; then state="the gateway does not reach it any more"; fi
  echo "${state:-its state is not readable}" >"$KREAD_ERR"
  return 1
}

# iso_ip <namespace> <service>: the Service's address, or a failure line and nothing.
iso_ip() { kread --nonempty kubectl -n "$1" get service "$2" -o jsonpath='{.spec.clusterIP}'; }

# iso_wait <node> <image> <listener ip:port>: a sandbox on that node that is only the live release's
# supervisor, started as in a real sandbox, but with an identity file that does not exist: after its
# wait it never sends a request. No code of an app is in the pod, so nobody else writes its log.
# It asks for the room of a real sandbox, more than the other probes: without room it is made again
# (room_again), never made smaller (card OPS-13).
iso_wait() {
  local node="$1" name="sandbox-wait-$1" spec line why err json phase i
  spec="$(sandbox_spec true | jq -c --arg n "$node" --arg i "$2" --arg u "http://$3" '.spec.nodeName = $n
    | .spec.activeDeadlineSeconds = 120 | .spec.terminationGracePeriodSeconds = 0
    | .spec.containers[0] += {image: $i, command: ["/ruum-supervisor", "run", "--launch-url", $u, "--identity-file", "/ruum/id/none", "--token-file", "/ruum/none"],
        resources: {requests: {cpu: "250m", memory: "32Mi"}, limits: {cpu: "250m", memory: "32Mi"}}}')"
  while :; do
    if ! pod_gone ruum-apps "$name"; then
      echo "FAIL the wait of a sandbox@$node: a leftover pod ruum-apps/$name could not be removed: $(kread_err)"; unrun=1
      return
    fi
    if ! make_pod ruum-apps "$name" --image="$2" --overrides="$spec"; then
      echo "FAIL the wait of a sandbox@$node: its pod was not made: $(kread_err)"; unrun=1
      drop_pod ruum-apps "$name"
      return
    fi
    line="" why="" phase=""
    # The start of the pod (an image to pull) and at most 10 s of the wait. The log is read after
    # the pod's end too, once.
    for ((i = 0; i < 30; i++)); do
      line="$(kubectl -n ruum-apps logs "$name" -c sandbox-probe 2>"$KREAD_ERR" | head -n 1)"
      [[ -z "$line" && "$phase" != Succeeded && "$phase" != Failed ]] || break
      if json="$(kubectl -n ruum-apps get pod "$name" -o json 2>/dev/null)"; then
        why="$(pod_no_room "$json")"
        [[ -z "$why" ]] || break
        phase="$(jq -r '.status.phase // ""' <<<"$json" 2>/dev/null)"
      fi
      sleep "$KUBE_POLL"
    done
    err=""
    [[ ! -s "$KREAD_ERR" ]] || err="$(kread_err)"
    drop_pod ruum-apps "$name"
    [[ -n "$why" ]] || break
    room_again "ruum-apps/$name" "$node" "$why" && continue
    echo "FAIL the wait of a sandbox@$node: not checked: no room on $node ($why)"; unrun=1
    return
  done
  if [[ "$line" =~ ^ruum-supervisor:\ the\ network\ policies\ hold\ after\ [0-9]+\ ms ]]; then
    echo "PASS the wait of a sandbox@$node: ${line#ruum-supervisor: }"
  elif [[ -n "$line" ]]; then
    echo "FAIL the wait of a sandbox@$node: $line"; fail=1
  elif [[ -n "$err" ]]; then
    echo "FAIL the wait of a sandbox@$node: not checked: the log of its pod could not be read (the pod did not start, or a cluster read failed): $err"; unrun=1
  else
    echo "FAIL the wait of a sandbox@$node: the supervisor of the live release says nothing about the network policies (a release from before card SBX-3)"; fail=1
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
  local snap out t n nodes=() ips=() node_t=() closed=() ctl builder dep peer="" peer_uid="" peer_outs=() api eg srv v rc
  if ! v="$(kread kubectl -n ruum get pods -l app=ruum-gateway -o name)"; then
    echo "FAIL the isolation of sandboxes and builds: not checked: cannot read the ruum-gateway pods: $(kread_err)"; unrun=1
    return
  elif [[ -z "${v//[[:space:]]/}" ]]; then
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
  v="$(iso_peer "${nodes[0]}")" || rc=$?
  if [[ $rc == 3 ]]; then
    echo "FAIL the isolation of sandboxes: not checked: no room on ${nodes[0]} ($(kread_err))"; unrun=1
  elif [[ $rc != 0 ]]; then
    echo "FAIL the isolation of sandboxes: the other sandbox (ruum-apps/sandbox-peer) did not start: $(kread_err)"; unrun=1
  else
    read -r peer peer_uid <<<"$v"
    peer="$peer:8080"
    out="$(probe inside ruum app=ruum-gateway -- "$peer")"
    check "gateway (control)" "$out" "$peer" open
  fi
  # The answers about the other sandbox are judged at the end, once it is known to have lived.
  closed=("${node_t[@]}" "$api" "$srv:8092")
  # A sandbox on the other sandbox's node and one on another node.
  for n in "${nodes[0]}" "${nodes[1]}"; do
    out="$(probe iso_sandbox "sandbox-probe-iso-$n" "$n" -- "$eg" "${closed[@]}" ${peer:+"$peer"})"
    peer_outs+=("sandbox@$n" "$out")
    check "sandbox@$n" "$out" "$eg" open
    for t in "${closed[@]}"; do check "sandbox@$n" "$out" "$t" closed; done
    # This pod has no wait: it tries from its container's start (after the init container), where a
    # sandbox runs its supervisor, which starts the app only once the policies hold. So a path that
    # is open only then shows the known window that the wait covers, and is a WARNING, as for the
    # build pod below. The proof is iso_wait, which stays strict (decision of run 46, P-266).
    v="$(iso_start "$out" "${closed[@]}" ${peer:+"$peer"} | tr '\n' ' ')"
    if [[ -n "$v" ]]; then
      echo "WARNING sandbox@$n: refused paths were open in the container's first moment, before the policy agent knew the pod: $v(known; a sandbox starts no app until they are closed, see \"the wait of a sandbox\"; not in this probe's result)"
    fi
  done

  # A build pod, while the release runs the builder (it mirrors the base image). Runs before
  # iso_waits, so that no other probe pod holds room then (card OPS-13).
  if ! dep="$(kread --nonempty kubectl -n ruum get deployment ruum-server -o json)" ||
    ! builder="$(jq -er '[.spec.template.spec.containers[].env[]? | select(.name == "RUUM_BUILDER") | .value] | first // ""' <<<"$dep" 2>&1)"; then
    echo "FAIL the isolation of builds: cannot read the live release (deployment ruum/ruum-server): $(kread_err)"; unrun=1
  elif [[ "$builder" != kubernetes ]]; then
    echo "SKIP the isolation of builds: the live release runs no Kubernetes builder"
  else
    closed=("${node_t[@]}" "$api" "${a[gw]}" "${a[srv]}" "${a[int]}" "${a[rt]}" "${a[pg]}" "${a[spice]}" "${a[dns]}" "${a[reg]}"
      "$srv:8091" "$srv:8493" 169.254.169.254:80 1.1.1.1:443)
    out="$(probe iso_build build-probe -- "$eg" "$srv:8092" "${closed[@]}" ${peer:+"$peer"})"
    peer_outs+=(build-pod "$out")
    check build-pod "$out" "$eg" open
    check build-pod "$out" "$srv:8092" open
    for t in "${closed[@]}"; do check build-pod "$out" "$t" closed; done
    # Known and open (card SBX-2, N-1): the policy agent learns a new pod's address up to 100 ms
    # after the pod starts, and lets its packets pass until then. This probe pod does not wait; the
    # real build program does: it fetches and runs nothing until the Kubernetes API and its node are
    # silent while the build channel answers, three times in a row (BUILD_SCRIPT, crates/ruum-runtime/src/builder/kube.rs), and fails
    # the build when that takes over 30 s. So this does not fail the release.
    n="$(iso_start "$out" "${closed[@]}" ${peer:+"$peer"} | grep -c .)"
    [[ "$n" == 0 ]] || echo "WARNING build-pod: $n refused paths were open in the pod's first moment, before the policy agent knew the pod (known, card SBX-2 N-1; a build runs no code until they are closed; not in this probe's result)"
  fi

  # The paths to the other sandbox. When it did not live to the end, "closed" proves nothing: such a
  # path was not checked. An "open" is a wrong answer all the same, and no answer stays what it is.
  if [[ -n "$peer" ]]; then
    v=""
    if iso_peer_lives "$peer" "$peer_uid"; then echo "PASS gateway (control, after the probes) -> $peer open"
    else
      v="$(kread_err)"
      echo "FAIL the other sandbox (ruum-apps/sandbox-peer) is not proven to have lived until the end of the probes: $v"; unrun=1
    fi
    for ((t = 0; t < ${#peer_outs[@]}; t += 2)); do
      if [[ -n "$v" && "$(answers "${peer_outs[t + 1]}" "$peer" | awk '{ print $2 }' | sort -u)" == closed ]]; then
        echo "FAIL ${peer_outs[t]} -> $peer: not checked: closed, but the other sandbox may have been dead ($v)"; unrun=1
      else
        check "${peer_outs[t]}" "${peer_outs[t + 1]}" "$peer" closed
      fi
    done
  fi

  # No earlier probe pod may hold the room that sandbox-wait-* asks for (card OPS-13).
  drop_pod ruum-apps sandbox-peer
  iso_waits "${nodes[0]}" "${nodes[1]}"
}
isolation
