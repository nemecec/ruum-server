#!/usr/bin/env bash
# Tests of ops/netpol-isolation.sh (card SBX-2, finding S-8), offline, with a fake kubectl: every
# node address, the Kubernetes API, another sandbox and (from a build pod) the platform's Services
# are tried from a sandbox on two nodes and from a build pod; a path that is open, a control that is
# closed, a node list that cannot be read and an agent that fails open are FAIL lines.
# The section runs with the functions of ops/netpol-probe.sh; the fake kubectl runs the probes' own
# commands with a fake nc (or node), which answer from a list of open paths.
# Needs jq. Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OPS="$HERE/../ops"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

mkdir -p "$TMP/bin"
# The clock moves only when somebody sleeps: the waiting for room ends by the clock.
printf '#!/usr/bin/env bash\necho $(($(cat "$FAKE_STATE/clock" 2>/dev/null || echo 0) + $1)) >"$FAKE_STATE/clock"\n' >"$TMP/bin/sleep"
printf '#!/usr/bin/env bash\necho $((1000 + $(cat "$FAKE_STATE/clock" 2>/dev/null || echo 0)))\n' >"$TMP/bin/date"
# nc -z -w 3 HOST PORT and node -e JS TARGETS...: open when "$WHO TARGET" is in the list.
cat >"$TMP/bin/nc" <<'EOF2'
#!/usr/bin/env bash
grep -qxF "$WHO $4:$5" "$OPEN"
EOF2
cat >"$TMP/bin/kubectl" <<'EOF2'
#!/usr/bin/env bash
S="$FAKE_STATE" ns=""
printf 'kubectl %s\n' "$*" >>"$S/calls"
if [[ "$1" == -n ]]; then ns="$2"; shift 2; fi
all="$*"
# The other sandbox ends (its deadline, an eviction) when the pod FAKE_PEER_ENDS is made.
peer_ended() { [[ -n "${FAKE_PEER_ENDS:-}" && -e "$S/pod-$FAKE_PEER_ENDS" ]]; }
answer() { WHO="$1" OPEN="$S/open" bash -c "$2"; }
is_no_room() {
  local pod="$1" runs
  [[ "$pod" == ${FAKE_NO_ROOM_POD:-} ]] || return 1 # a pattern
  runs="$(cat "$S/runs-$pod" 2>/dev/null || echo 1)"
  [[ "${FAKE_NO_ROOM_N:-0}" == 0 || "$runs" -le "${FAKE_NO_ROOM_N:-0}" ]]
}
no_room_json() {
  local reason="${FAKE_NO_ROOM_REASON:-OutOfcpu}"
  local msg="Node didn't have enough resource: cpu, requested: 300, used: 1750, capacity: 1950"
  msg="${FAKE_NO_ROOM_MSG:-$msg}"
  if [[ "$reason" == Unschedulable ]]; then
    jq -nc --arg m "$msg" '{status:{phase:"Pending",conditions:[{type:"PodScheduled",status:"False",reason:"Unschedulable",message:$m}]}}'
  else
    jq -nc --arg r "$reason" --arg m "$msg" '{status:{phase:"Failed",reason:$r,message:$m}}'
  fi
}
case "$1 $2" in
  "delete pod") exit 0 ;;
  "get nodes")
    [[ -z "${FAKE_NO_NODES:-}" ]] || { echo "connection refused" >&2; exit 1; }
    jq -n --argjson n "${FAKE_NODES:-3}" '{items: [range(1; $n + 1) | {metadata: {name: "n\(.)"}, status: {addresses: [{type: "InternalIP", address: "10.20.1.\(.)"}]}}]}' ;;
  "get service") case "$3" in
      kubernetes) echo -n 10.96.0.1 ;; ruum-egress) echo -n 10.96.1.1 ;; ruum-gateway) echo -n 10.96.1.2 ;;
      ruum-server) echo -n 10.96.1.3 ;; ruum-server-internal) echo -n 10.96.1.4 ;; ruum-runtime-api) echo -n 10.96.1.5 ;;
      pg-rw) echo -n 10.96.1.6 ;; spicedb) echo -n 10.96.1.7 ;; kube-dns) echo -n 10.96.1.8 ;; ruum-registry) echo -n 10.96.1.9 ;; ruum-supervisor) echo -n 10.96.1.10 ;;
      *) echo "no service $3" >&2; exit 1 ;;
    esac ;;
  "get deployment") echo '{"spec":{"template":{"spec":{"containers":[{"env":[{"name":"RUUM_BUILDER","value":"'"${FAKE_BUILDER-kubernetes}"'"},{"name":"RUUM_KUBE_SUPERVISOR_IMAGE","value":"'"${FAKE_SUPERVISOR-r/sup@sha256:new}"'"}]}]}}}}' ;;
  "get pods") case "$all" in
      *app=ruum-gateway*"-o name"*) [[ -n "${FAKE_NO_GATEWAY:-}" ]] || echo pod/ruum-gateway-0 ;;
      *app=ruum-gateway*) echo -n ruum-gateway-0 ;;
      *app=ruum-server*) echo -n 10.244.0.5 ;;
      # The agents: n2's has the arguments FAKE_AGENT and the readiness FAKE_AGENT_READY.
      *app=kube-network-policies*)
        jq -n --argjson n "${FAKE_NODES:-3}" --arg a "${FAKE_AGENT---fail-open=false}" --arg r "${FAKE_AGENT_READY-True}" '{items: [range(1; $n + 1)
          | {metadata: {name: "agent-\(.)"}, spec: {nodeName: "n\(.)", containers: [{args: (["/bin/netpol", "--nfqueue-id=98"] + [if . == 2 then $a else "--fail-open=false" end])}]},
             status: {conditions: [{type: "Ready", status: (if . == 2 then $r else "True" end)}]}}]}' ;;
      *) echo "fake kubectl: unexpected $all" >&2; exit 9 ;;
    esac ;;
  "get pod") case "$all" in
      # pod_gone: gone, but FAKE_STAYS once it was made.
      *"--ignore-not-found -o name"*) [[ "$3" != "${FAKE_STAYS:-}" || ! -e "$S/pod-$3" ]] || echo "pod/$3" ;;
      *"-o json")
        if is_no_room "$3"; then
          no_room_json
        elif [[ "$3" == sandbox-peer && -n "${FAKE_PEER_PENDING:-}" ]]; then
          echo '{"status":{"phase":"Pending"}}'
        elif [[ "$3" == sandbox-peer ]] && peer_ended; then
          echo '{"metadata":{"uid":"u1"},"status":{"phase":"Failed","reason":"DeadlineExceeded","podIP":"10.244.1.9","conditions":[{"type":"Ready","status":"False"}]}}'
        elif [[ "$3" == sandbox-peer ]]; then
          uid=u1
          [[ -z "${FAKE_PEER_REPLACED:-}" || ! -e "$S/pod-build-probe" ]] || uid=u2
          echo '{"metadata":{"uid":"'"$uid"'"},"status":{"phase":"Running","podIP":"10.244.1.9","conditions":[{"type":"Ready","status":"True"}]}}'
        else
          echo '{"status":{"phase":"Succeeded"}}'
        fi ;;
      *Ready*) echo -n "Running True" ;;
      *) echo -n Completed ;;
    esac ;;
  run\ *)
    o="$(sed -n 's/^--overrides=//p' < <(printf '%s\n' "$@"))"
    printf '%s\n' "$o" >"$S/pod-$2"
    runs=$(($(cat "$S/runs-$2" 2>/dev/null || echo 0) + 1))
    echo "$runs" >"$S/runs-$2"
    case "$ns/$2" in
      ruum-apps/sandbox-peer) exit 0 ;;
      # FAKE_RUN_LOST: the pod is made, but the answer is lost.
      ruum-apps/sandbox-wait-*) [[ -z "${FAKE_RUN_LOST:-}" ]] || { echo "unexpected EOF" >&2; exit 1; } ;;
      ruum-builds/build-probe | ruum-apps/* | netpol-probe/*) exit 0 ;;
      *) echo "fake kubectl: unexpected $all" >&2; exit 9 ;;
    esac ;;
  debug\ *)
    name=""
    while [[ $# -gt 0 && "$1" != -- ]]; do [[ "$1" == -c ]] && name="$2"; shift; done
    printf '%s\n' "$4" >"$S/cmd-$name" ;;
  # The supervisor's own pod: empty when no room (container never started), else what FAKE_WAIT says.
  logs\ sandbox-wait-*)
    if is_no_room "$2"; then
      echo "Error from server (BadRequest): container \"sandbox-probe\" in pod \"$2\" is waiting to start" >&2
      exit 1
    fi
    [[ -z "${FAKE_LOG_LOST:-}" ]] || { echo "Unable to connect to the server: EOF" >&2; exit 1; }
    printf '%s\n' "${FAKE_WAIT-ruum-supervisor: the network policies hold after 412 ms (before: the refused path x answered)}" ;;
  logs\ build-probe*)
    for t in $(jq -r '.spec.containers[0].command[3:][]' "$S/pod-build-probe"); do
      if grep -qxF "build $t" "$S/open"; then echo "$t open"; else echo "$t closed"; fi
    done
    [[ -z "${FAKE_START:-}" ]] || echo "$FAKE_START open-at-start" ;;
  logs\ sandbox-probe-iso-*)
    [[ -z "${FAKE_SANDBOX_START:-}" ]] || echo "$FAKE_SANDBOX_START open-at-start"
    answer "sandbox@$(jq -r .spec.nodeName "$S/pod-$2")" "$(jq -r '.spec.containers[0].command[2]' "$S/pod-$2")" ;;
  logs\ probe-iso*)
    answer unknown "$(jq -r '.spec.containers[0].command[2]' "$S/pod-$2")" ;;
  logs\ *)
    if [[ -n "${FAKE_GATEWAY_LOST:-}" && -e "$S/pod-build-probe" ]]; then echo "Unable to connect to the server: EOF" >&2; exit 1; fi
    if peer_ended || [[ -n "${FAKE_PEER_DEAF:-}" && -e "$S/pod-build-probe" ]]; then
      sed -i.bak '/^gateway 10\.244\.1\.9:8080$/d' "$S/open"
    fi
    answer gateway "$(cat "$S/cmd-$4")" ;;
  *) echo "fake kubectl: unexpected $all" >&2; exit 9 ;;
esac
EOF2
chmod +x "$TMP/bin/"*

# The section with the functions of the probe, without its other sections.
{
  sed -n '1,/^ALL=(/p' "$OPS/netpol-probe.sh" | sed '$d'
  sed -n '/^inside() {/,/^}/p;/^NODE22_BASE=/p' "$OPS/netpol-probe.sh"
  printf '. "$OPS/netpol-isolation.sh"\necho "fail=$fail unrun=$unrun infra=$infra"\n'
} | sed 's#\$(dirname "\${BASH_SOURCE\[0\]}")#$OPS#' >"$TMP/section.sh"
grep -qF '. "$OPS/kube-read.sh"' "$TMP/section.sh" || bad "netpol-isolation: the functions of netpol-probe.sh were not found"

NODE_PORTS="10250 6443 50000 50001 2379 2380"
open_paths() {
  local n p
  for n in 1 2 3; do for p in $NODE_PORTS; do echo "unknown 10.20.1.$n:$p"; done; done
  printf '%s\n' "unknown 10.96.0.1:443" "gateway 10.244.1.9:8080" "sandbox@n1 10.96.1.1:3128" "sandbox@n2 10.96.1.1:3128" \
    "build 10.96.1.1:3128" "build 10.244.0.5:8092"
}
# section NAME [VAR=VALUE...] [-- +LINE | -LINE]: runs it with one open path more or less; $OUT, $S.
section() {
  local name="$1" envs=() change=""
  shift
  S="$TMP/$name"
  mkdir -p "$S"
  while [[ $# -gt 0 && "$1" != -- ]]; do envs+=("$1"); shift; done
  [[ $# -gt 0 ]] && change="$2"
  open_paths >"$S/open"
  case "$change" in
    +*) echo "${change#+}" >>"$S/open" ;;
    -*) grep -vxF -- "${change#-}" "$S/open" >"$S/open2"; mv "$S/open2" "$S/open" ;;
  esac
  OUT="$(env PATH="$TMP/bin:$PATH" OPS="$OPS" FAKE_STATE="$S" NETPOL_PROBE_PAUSE=0 NETPOL_PROBE_ROOM_WAIT=30 NETPOL_PROBE_ROOM_PAUSE=15 KUBE_READ_PAUSE=0 KUBE_POLL=0 ${envs[@]+"${envs[@]}"} bash "$TMP/section.sh" 2>&1)"
}
has() { [[ "$OUT" == *"$1"* ]] && ok "netpol-isolation: $2" || { bad "netpol-isolation: $2 (no '$1')"; grep -v '^PASS' <<<"$OUT" | head -8 | sed 's/^/     /'; }; }
hasnt() { [[ "$OUT" != *"$1"* ]] && ok "netpol-isolation: $2" || { bad "netpol-isolation: $2 ('$1' in the output)"; grep -F -- "$1" <<<"$OUT" | head -5 | sed 's/^/     /'; }; }

echo "== netpol-isolation.sh: every path answers as the policies say"
section good
has "fail=0 unrun=0 infra=0" "all paths as expected"
hasnt "FAIL" "no FAIL line"
miss=""
for who in sandbox@n1 sandbox@n2 build-pod; do
  for n in 1 2 3; do for p in $NODE_PORTS; do
    [[ "$OUT" == *"PASS $who -> 10.20.1.$n:$p closed"* ]] || miss+=" $who->10.20.1.$n:$p"
  done; done
  for t in 10.96.0.1:443 10.244.1.9:8080; do [[ "$OUT" == *"PASS $who -> $t closed"* ]] || miss+=" $who->$t"; done
done
for t in 10.96.1.2:8494 10.96.1.3:8491 10.96.1.4:8493 10.96.1.5:80 10.96.1.6:5432 10.96.1.7:8443 10.96.1.8:53 10.96.1.9:5000 \
  10.244.0.5:8091 10.244.0.5:8493 169.254.169.254:80 1.1.1.1:443; do
  [[ "$OUT" == *"PASS build-pod -> $t closed"* ]] || miss+=" build-pod->$t"
done
[[ -z "$miss" ]] && ok "netpol-isolation: every node port, the API, the other sandbox and the Services are tried from each side" || bad "netpol-isolation: paths not checked:$miss"
[[ "$(jq -r .spec.nodeName "$S/pod-sandbox-peer")" == n1 ]] && ok "netpol-isolation: the other sandbox is on the first sandbox's node and not on the second's" || bad "netpol-isolation: the other sandbox is on an unexpected node"
# Every earlier probe pod is deleted (--wait=true) and read back as gone before sandbox-wait-n1 starts (card OPS-13).
wait_start="$(grep -n 'run sandbox-wait-n1 ' "$S/calls" | head -n 1 | cut -d: -f1)"
gone_before() {
  local pod="$1" run del get
  run="$(grep -n "run $pod " "$S/calls" | tail -n 1 | cut -d: -f1)"
  del="$(grep -n "delete pod $pod --ignore-not-found --wait=true" "$S/calls" | tail -n 1 | cut -d: -f1)"
  get="$(grep -n "get pod $pod --ignore-not-found -o name" "$S/calls" | tail -n 1 | cut -d: -f1)"
  [[ -n "$run" && -n "$del" && -n "$get" && -n "$wait_start" && "$run" -lt "$del" && "$del" -lt "$get" && "$get" -lt "$wait_start" ]]
}
gone_before sandbox-peer && ok "netpol-isolation: the other sandbox is deleted and confirmed gone before sandbox-wait-n1 starts" || bad "netpol-isolation: sandbox-peer was not gone before sandbox-wait-n1"
gone_before probe-iso && gone_before sandbox-probe-iso-n1 && gone_before sandbox-probe-iso-n2 && gone_before build-probe &&
  ok "netpol-isolation: probe-iso, sandbox-probe-iso-* and build-probe are gone before sandbox-wait-n1 starts" || bad "netpol-isolation: an earlier probe pod was not confirmed gone before sandbox-wait-n1"
# The build probe has the shape that the admission rules of ruum-builds want (builds-admission.yaml).
jq -e '.spec | .runtimeClassName == "gvisor" and .serviceAccountName == "ruum-build" and .automountServiceAccountToken == false
  and .restartPolicy == "Never" and .activeDeadlineSeconds <= 3600 and (.volumes | not) and (.initContainers | not) and (.containers | length) == 1
  and (.containers[0] | (.image | test("^registry\\.ruum\\.internal:5000/ruum-base/node22@sha256:[0-9a-f]{64}$"))
    and .resources.limits.cpu != null and .resources.limits.memory != null and .securityContext.readOnlyRootFilesystem == true)' "$S/pod-build-probe" >/dev/null &&
  ok "netpol-isolation: the build probe has the shape of a build pod" || bad "netpol-isolation: the admission rules of ruum-builds would refuse the build probe"

echo "== netpol-isolation.sh: open paths and closed controls"
section kubelet -- "+sandbox@n2 10.20.1.2:10250"
has "FAIL sandbox@n2 -> 10.20.1.2:10250: got 'open' (try 1), want closed" "a sandbox that reaches its own node's kubelet fails"
has "fail=1" "and fails the probe"
section peer -- "+sandbox@n1 10.244.1.9:8080"
has "FAIL sandbox@n1 -> 10.244.1.9:8080: got 'open' (try 1), want closed" "a sandbox that reaches another sandbox fails"
section build -- "+build 169.254.169.254:80"
has "FAIL build-pod -> 169.254.169.254:80: got 'open' (try 1), want closed" "a build that reaches the metadata address fails"
section control -- "-unknown 10.20.1.3:2379"
has "FAIL unknown-pod (control) -> 10.20.1.3:2379: got 'closed' (try 1), want open" "a node port that does not answer the control fails (the closed paths would prove nothing)"
section gwcontrol -- "-gateway 10.244.1.9:8080"
has "FAIL gateway (control) -> 10.244.1.9:8080: got 'closed' (try 1), want open" "another sandbox that does not listen fails"

echo "== netpol-isolation.sh: the policy agent, reads and releases without the runtime"
section failopen FAKE_AGENT=
has "FAIL the policy agent of n2 lets packets pass when its queue is full" "one agent of an earlier rollout that fails open is a FAIL line"
has "PASS the policy agent of n1 drops what it cannot check" "and the other agents pass"
has "fail=1" "and fails the probe"
section notready FAKE_AGENT_READY=False
has "FAIL the policy agent of n2: no ready agent runs there" "a node without a ready agent fails"
section start FAKE_START=10.20.1.1:6443
has "WARNING build-pod: 1 refused paths were open in the pod's first moment" "a path open to a build only at its start is a warning (known, N-1)"
has "fail=0 unrun=0 infra=0" "and no failure"
section sbstart FAKE_SANDBOX_START=10.20.1.1:6443
has "WARNING sandbox@n1: refused paths were open in the container's first moment, before the policy agent knew the pod: 10.20.1.1:6443 " "a path open to a pod without the wait only at its start is a warning (decision of run 46)"
has "PASS the wait of a sandbox@n1: " "and the strict proof is the wait of the supervisor"
has "fail=0 unrun=0 infra=0" "and no failure"
section sbstartnowait FAKE_SANDBOX_START=10.20.1.1:6443 FAKE_WAIT=
has "FAIL the wait of a sandbox@n1" "with a supervisor that does not wait the same path fails the probe"
has "fail=1" "by the row of the wait"
echo "== netpol-isolation.sh: the wait of the sandboxes"
section waits
for n in n1 n2; do has "PASS the wait of a sandbox@$n: the network policies hold after 412 ms (before: " "the wait on $n is read from the log of the supervisor's own pod"; done
jq -e '.spec | .nodeName == "n1" and .runtimeClassName == "gvisor" and .serviceAccountName == "ruum-sandbox"
  and .automountServiceAccountToken == false and (.initContainers | length) == 1 and .initContainers[0].name == "ruum-supervisor"
  and (.containers | length) == 1
  and .containers[0].image == "r/sup@sha256:new" and .containers[0].command[0:4] == ["/ruum-supervisor", "run", "--launch-url", "http://10.96.1.10:8091"]
  and .containers[0].command[4:6] == ["--identity-file", "/ruum/id/none"]
  and .containers[0].resources.requests.cpu == "250m" and .containers[0].resources.requests.memory == "32Mi"
  and .containers[0].resources.limits.cpu == "250m" and .containers[0].resources.limits.memory == "32Mi"' "$S/pod-sandbox-wait-n1" >/dev/null &&
  ok "netpol-isolation: that pod keeps the full sandbox shape (requests, gvisor, supervisor, no identity)" || bad "netpol-isolation: the pod of the wait has an unexpected shape"
grep -q 'delete pod sandbox-wait-n2 --ignore-not-found --wait=true' "$S/calls" && ok "netpol-isolation: and is deleted and waited on at the end" || bad "netpol-isolation: the pod of the wait stays"
section waitfails "FAKE_WAIT=ruum-supervisor: the launch failed: the network policies do not hold for this sandbox after 10 s"
has "FAIL the wait of a sandbox@n1: ruum-supervisor: the launch failed: the network policies do not hold" "policies that do not hold fail"
has "fail=1" "and fail the probe"
section nowait FAKE_WAIT=
has "FAIL the wait of a sandbox@n1: the supervisor of the live release says nothing about the network policies" "a supervisor without the wait fails"
has "fail=1" "and marks fail=1"
section runlost FAKE_RUN_LOST=1
has "FAIL the wait of a sandbox@n1: its pod was not made" "a pod whose creation has no answer fails"
has "fail=0 unrun=1 infra=0" "a pod that could not be made is unrun, not a wrong answer"
grep -q 'delete pod sandbox-wait-n1 --ignore-not-found --wait=true' "$S/calls" && ok "netpol-isolation: and is deleted all the same" || bad "netpol-isolation: a pod whose creation has no answer stays"

echo "== netpol-isolation.sh: no room on a node (card OPS-13)"
section wait_outofcpu_ok FAKE_NO_ROOM_POD=sandbox-wait-n1 FAKE_NO_ROOM_REASON=OutOfcpu FAKE_NO_ROOM_N=2
has "WAIT ruum-apps/sandbox-wait-n1: waiting for room on n1 (OutOfcpu: Node didn't have enough resource: cpu, requested: 300, used: 1750, capacity: 1950)" "prints a WAIT line with the node and OutOfcpu reason"
[[ "$(cat "$S/runs-sandbox-wait-n1" 2>/dev/null)" == 3 ]] && ok "netpol-isolation: sandbox-wait-n1 was made 3 times until room opened" || bad "netpol-isolation: sandbox-wait-n1 ran $(cat "$S/runs-sandbox-wait-n1" 2>/dev/null) times, want 3"
has "PASS the wait of a sandbox@n1:" "passes once room opens on n1"
has "fail=0 unrun=0 infra=0" "no failure when room opens in time"

section wait_outofcpu_end FAKE_NO_ROOM_POD=sandbox-wait-n1 FAKE_NO_ROOM_REASON=OutOfcpu
has "WAIT ruum-apps/sandbox-wait-n1: waiting for room on n1 (OutOfcpu:" "waits for room on n1"
[[ "$(cat "$S/runs-sandbox-wait-n1" 2>/dev/null)" == 3 ]] && ok "netpol-isolation: bounded retries when OutOfcpu stays to the end" || bad "netpol-isolation: sandbox-wait-n1 ran $(cat "$S/runs-sandbox-wait-n1" 2>/dev/null) times, want 3"
has "FAIL the wait of a sandbox@n1: not checked: no room on n1 (OutOfcpu: Node didn't have enough resource: cpu, requested: 300, used: 1750, capacity: 1950)" "fails with 'not checked: no room on n1' when OutOfcpu stays"
hasnt "PASS the wait of a sandbox@n1" "never PASS when no room to the end"
hasnt "SKIP the wait" "never skipped when no room to the end"
has "PASS the wait of a sandbox@n2:" "still checks n2"
has "fail=0 unrun=1 infra=0" "sets unrun=1 (not fail=1) when no room to the end"

section wait_outofmem_end FAKE_NO_ROOM_POD=sandbox-wait-n1 FAKE_NO_ROOM_REASON=OutOfmemory "FAKE_NO_ROOM_MSG=Node didn't have enough resource: memory"
has "WAIT ruum-apps/sandbox-wait-n1: waiting for room on n1 (OutOfmemory: Node didn't have enough resource: memory)" "waits on OutOfmemory"
has "FAIL the wait of a sandbox@n1: not checked: no room on n1 (OutOfmemory: Node didn't have enough resource: memory)" "fails with 'not checked: no room on n1' on OutOfmemory"
has "fail=0 unrun=1 infra=0" "OutOfmemory to the end is unrun=1"

section wait_unsched_end FAKE_NO_ROOM_POD=sandbox-wait-n1 FAKE_NO_ROOM_REASON=Unschedulable "FAKE_NO_ROOM_MSG=0/3 nodes are available: 1 Insufficient cpu."
has "WAIT ruum-apps/sandbox-wait-n1: waiting for room on n1 (Unschedulable: 0/3 nodes are available: 1 Insufficient cpu.)" "waits on Unschedulable"
has "FAIL the wait of a sandbox@n1: not checked: no room on n1 (Unschedulable: 0/3 nodes are available: 1 Insufficient cpu.)" "fails with 'not checked: no room on n1' on Unschedulable"
has "fail=0 unrun=1 infra=0" "Unschedulable to the end is unrun=1"

section iso_sandbox_ok FAKE_NO_ROOM_POD=sandbox-probe-iso-n1 FAKE_NO_ROOM_REASON=OutOfcpu FAKE_NO_ROOM_N=1
has "WAIT ruum-apps/sandbox-probe-iso-n1: waiting for room on n1 (OutOfcpu:" "iso_sandbox waits on OutOfcpu"
[[ "$(cat "$S/runs-sandbox-probe-iso-n1" 2>/dev/null)" == 2 ]] && ok "netpol-isolation: sandbox-probe-iso-n1 was made again after waiting" || bad "netpol-isolation: sandbox-probe-iso-n1 ran $(cat "$S/runs-sandbox-probe-iso-n1" 2>/dev/null) times, want 2"
has "fail=0 unrun=0 infra=0" "iso_sandbox passes once room opens"

section iso_sandbox_end FAKE_NO_ROOM_POD=sandbox-probe-iso-n1 FAKE_NO_ROOM_REASON=OutOfcpu
has "FAIL sandbox@n1 -> 10.96.1.1:3128: not checked: no room on n1 (OutOfcpu:" "iso_sandbox fails with 'not checked: no room on n1' when room never opens"
hasnt "PASS sandbox@n1" "no PASS line for unchecked sandbox@n1"
hasnt "INFRA sandbox@n1" "no INFRA line for no-room sandbox@n1"
has "fail=0 unrun=1 infra=0" "iso_sandbox no room to the end is unrun=1"

section peer_ok FAKE_NO_ROOM_POD=sandbox-peer FAKE_NO_ROOM_REASON=OutOfmemory FAKE_NO_ROOM_N=1
has "WAIT ruum-apps/sandbox-peer: waiting for room on n1 (OutOfmemory:" "sandbox-peer waits on OutOfmemory"
has "PASS gateway (control) -> 10.244.1.9:8080 open" "sandbox-peer passes once room opens"
has "fail=0 unrun=0 infra=0" "no failure once sandbox-peer gets room"

section peer_end FAKE_NO_ROOM_POD=sandbox-peer FAKE_NO_ROOM_REASON=OutOfcpu
has "FAIL the isolation of sandboxes: not checked: no room on n1 (OutOfcpu:" "sandbox-peer fails with 'not checked: no room on n1' when room never opens"
has "fail=0 unrun=1 infra=0" "sandbox-peer no room to the end is unrun=1"

section build_unsched_end FAKE_NO_ROOM_POD=build-probe FAKE_NO_ROOM_REASON=Unschedulable "FAKE_NO_ROOM_MSG=0/3 nodes are available: 3 Insufficient memory."
has "WAIT ruum-builds/build-probe: waiting for room on any node (Unschedulable: 0/3 nodes are available: 3 Insufficient memory.)" "build-probe waits on Unschedulable"
has "FAIL build-pod -> 10.96.1.1:3128: not checked: no room on any node (Unschedulable: 0/3 nodes are available: 3 Insufficient memory.)" "build-probe fails with 'not checked: no room on any node'"
hasnt "PASS build-pod" "no PASS line for unchecked build-pod"
has "fail=0 unrun=1 infra=0" "build-probe no room to the end is unrun=1"

section peer_pending FAKE_PEER_PENDING=1
has "FAIL the isolation of sandboxes: the other sandbox (ruum-apps/sandbox-peer) did not start: the pod is not ready (phase Pending)" "a peer that never gets ready fails with the reason"
has "fail=0 unrun=1 infra=0" "and is unrun=1"

section loglost FAKE_LOG_LOST=1
has "FAIL the wait of a sandbox@n1: not checked: the log of its pod could not be read (the pod did not start, or a cluster read failed): Unable to connect to the server: EOF" "a log that cannot be read is not a wrong answer"
has "fail=0 unrun=1 infra=0" "and is unrun=1"

# One waiting for the whole run, not one for each pod.
section noroom_all "FAKE_NO_ROOM_POD=*"
[[ "$(grep -c '^WAIT ' <<<"$OUT")" == 2 ]] && ok "netpol-isolation: all pods without room share one waiting of 30 s" || bad "netpol-isolation: $(grep -c '^WAIT ' <<<"$OUT") WAIT lines when no pod finds room, want 2"
[[ "$(grep '^PASS' <<<"$OUT" | grep -vc 'the policy agent of')" == 0 ]] && ok "netpol-isolation: and no path passes" || bad "netpol-isolation: a path passes without a pod"
has "fail=0 unrun=1 infra=0" "and the section is unrun=1"

# The peer outlives the waiting: a dead one would look closed.
section peer_lives
has "PASS gateway (control, after the probes) -> 10.244.1.9:8080 open" "the other sandbox is reached again after the last probe that finds it closed"
[[ "$(grep -n ' debug ruum-gateway-0 ' "$S/calls" | tail -n 1 | cut -d: -f1)" -gt "$(grep -n 'run build-probe ' "$S/calls" | tail -n 1 | cut -d: -f1)" ]] &&
  ok "netpol-isolation: that control runs after the build probe" || bad "netpol-isolation: the last control of the other sandbox runs before the build probe"
# dead NAME REASON [VAR=VALUE...]: the peer listened at the first control and is not proven at the end.
dead() {
  local name="$1" reason="$2" who
  shift 2
  section "$name" "$@"
  has "PASS gateway (control) -> 10.244.1.9:8080 open" "$name: the first control passes"
  has "FAIL the other sandbox (ruum-apps/sandbox-peer) is not proven to have lived until the end of the probes: $reason" "$name: says why"
  for who in sandbox@n1 sandbox@n2 build-pod; do
    has "FAIL $who -> 10.244.1.9:8080: not checked: closed, but the other sandbox may have been dead ($reason)" "$name: the closed path of $who is not checked"
  done
  hasnt "-> 10.244.1.9:8080 closed" "$name: no closed path to it passes"
  has "fail=0 unrun=1 infra=0" "$name: is unrun=1"
}
dead peer_ends_first "phase Failed, DeadlineExceeded" FAKE_PEER_ENDS=sandbox-probe-iso-n1
dead peer_ends_last "phase Failed, DeadlineExceeded" FAKE_PEER_ENDS=build-probe
dead peer_replaced "it is another pod now" FAKE_PEER_REPLACED=1
dead peer_deaf "the gateway does not reach it any more" FAKE_PEER_DEAF=1
dead peer_unproven "the gateway's probe gave no answer: Unable to connect to the server: EOF" FAKE_GATEWAY_LOST=1
section peer_ends_open FAKE_PEER_ENDS=build-probe -- "+sandbox@n1 10.244.1.9:8080"
has "FAIL sandbox@n1 -> 10.244.1.9:8080: got 'open' (try 1), want closed" "a sandbox that reached the other one before its end is a wrong answer"
has "fail=1 unrun=1 infra=0" "and fails the probe"
section peer_ends_nobuilder FAKE_BUILDER= FAKE_PEER_ENDS=sandbox-probe-iso-n2
has "fail=0 unrun=1 infra=0" "the other sandbox is checked at the end also without a builder"
# The listener is the container's only process: a shell that starts it again could hide a gap.
jq -e '.spec.restartPolicy == "Never" and .spec.containers[0].command == ["sh", "-c", "exec nc -lk -p 8080 -e true"]' "$TMP/peer_lives/pod-sandbox-peer" >/dev/null &&
  ok "netpol-isolation: the pod of the other sandbox ends when its listener ends" || bad "netpol-isolation: the other sandbox can live without its listener"
section deadline NETPOL_PROBE_ROOM_WAIT=1020
[[ "$(jq -r .spec.activeDeadlineSeconds "$S/pod-sandbox-peer")" == 2820 ]] && ok "netpol-isolation: the other sandbox lives as long as the probes can wait for room" || bad "netpol-isolation: the other sandbox can end before the probes that find it closed"

section stays FAKE_STAYS=sandbox-probe-iso-n1 KUBE_READ_TRIES=2
has "WARNING the probe pod ruum-apps/sandbox-probe-iso-n1 could not be removed: " "a finished pod that stays is a warning"
has "WARNING the probe pod ruum-apps/sandbox-probe-iso-n1 is still there: " "the end of the run tries again and names it"
has "fail=0 unrun=0 infra=0" "and does not change the result"
jq -e '.spec.activeDeadlineSeconds == 300' "$S/pod-sandbox-probe-iso-n1" >/dev/null && ok "netpol-isolation: and such a pod ends itself" || bad "netpol-isolation: a probe pod has no deadline"

section nodriver FAKE_SUPERVISOR=
has "SKIP the wait of the sandboxes: the live release does not run the Kubernetes driver" "a release without the driver skips the wait"
section nonodes FAKE_NO_NODES=1
has "FAIL the isolation of sandboxes and builds: the nodes could not be read" "an unread node list fails"
has "fail=0 unrun=1 infra=0" "an unread node list is unrun=1"
section onenode FAKE_NODES=1
has "FAIL the isolation of sandboxes: one node only" "one node fails (no path to another node)"
has "fail=0 unrun=1 infra=0" "one node only is unrun=1"
section nobuilder FAKE_BUILDER=
has "SKIP the isolation of builds" "a release without the builder skips the builds"
has "PASS sandbox@n1 -> 10.244.1.9:8080 closed" "and still checks the sandboxes"
section nogateway FAKE_NO_GATEWAY=1
has "SKIP the isolation of sandboxes and builds: no ruum-gateway pod" "a release without the app runtime skips the section"

[[ $failed == 0 ]] && echo "netpol-isolation: all passed"
exit "$failed"
