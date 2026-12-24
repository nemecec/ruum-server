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
printf '#!/usr/bin/env bash\nexit 0\n' >"$TMP/bin/sleep"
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
answer() { WHO="$1" OPEN="$S/open" bash -c "$2"; }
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
      *"--ignore-not-found -o name"*) ;; # pod_gone: gone
      *podIP*) echo -n 10.244.1.9 ;;
      *Ready*) echo -n "Running True" ;;
      *) echo -n Completed ;;
    esac ;;
  run\ *)
    o="$(sed -n 's/^--overrides=//p' < <(printf '%s\n' "$@"))"
    printf '%s\n' "$o" >"$S/pod-$2"
    case "$ns/$2" in
      ruum-apps/sandbox-peer) exit 0 ;;
      # FAKE_RUN_LOST: the pod is made, but the answer is lost.
      ruum-apps/sandbox-wait-*) [[ -z "${FAKE_RUN_LOST:-}" ]] || { echo "unexpected EOF" >&2; exit 1; } ;;
      ruum-builds/build-probe)
        for t in $(jq -r '.spec.containers[0].command[3:][]' <<<"$o"); do
          if grep -qxF "build $t" "$S/open"; then echo "$t open"; else echo "$t closed"; fi
        done
        [[ -z "${FAKE_START:-}" ]] || echo "$FAKE_START open-at-start" ;;
      ruum-apps/*)
        [[ -z "${FAKE_SANDBOX_START:-}" ]] || echo "$FAKE_SANDBOX_START open-at-start"
        answer "sandbox@$(jq -r .spec.nodeName <<<"$o")" "$(jq -r '.spec.containers[0].command[2]' <<<"$o")" ;;
      netpol-probe/*) answer unknown "$(jq -r '.spec.containers[0].command[2]' <<<"$o")" ;;
      *) echo "fake kubectl: unexpected $all" >&2; exit 9 ;;
    esac ;;
  debug\ *)
    name=""
    while [[ $# -gt 0 && "$1" != -- ]]; do [[ "$1" == -c ]] && name="$2"; shift; done
    printf '%s\n' "$4" >"$S/cmd-$name" ;;
  # The supervisor's own pod: what FAKE_WAIT says.
  logs\ sandbox-wait-*) printf '%s\n' "${FAKE_WAIT-ruum-supervisor: the network policies hold after 412 ms (before: the refused path x answered)}" ;;
  logs\ *) answer gateway "$(cat "$S/cmd-$4")" ;;
  *) echo "fake kubectl: unexpected $all" >&2; exit 9 ;;
esac
EOF2
chmod +x "$TMP/bin/"*

# The section with the functions of the probe, without its other sections.
{
  sed -n '1,/^ALL=(/p' "$OPS/netpol-probe.sh" | sed '$d'
  sed -n '/^inside() {/,/^}/p;/^NODE22_BASE=/p' "$OPS/netpol-probe.sh"
  printf '. "$OPS/netpol-isolation.sh"\necho "fail=$fail infra=$infra"\n'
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
  OUT="$(env PATH="$TMP/bin:$PATH" OPS="$OPS" FAKE_STATE="$S" NETPOL_PROBE_PAUSE=0 KUBE_READ_PAUSE=0 KUBE_POLL=0 ${envs[@]+"${envs[@]}"} bash "$TMP/section.sh" 2>&1)"
}
has() { [[ "$OUT" == *"$1"* ]] && ok "netpol-isolation: $2" || { bad "netpol-isolation: $2 (no '$1')"; grep -v '^PASS' <<<"$OUT" | head -8 | sed 's/^/     /'; }; }
hasnt() { [[ "$OUT" != *"$1"* ]] && ok "netpol-isolation: $2" || { bad "netpol-isolation: $2 ('$1' in the output)"; grep -F -- "$1" <<<"$OUT" | head -5 | sed 's/^/     /'; }; }

echo "== netpol-isolation.sh: every path answers as the policies say"
section good
has "fail=0 infra=0" "all paths as expected"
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
grep -q 'delete pod sandbox-peer --ignore-not-found --wait=false' "$S/calls" && ok "netpol-isolation: the other sandbox is deleted at the end" || bad "netpol-isolation: the other sandbox stays"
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
has "fail=0 infra=0" "and no failure"
section sbstart FAKE_SANDBOX_START=10.20.1.1:6443
has "WARNING sandbox@n1: refused paths were open in the container's first moment, before the policy agent knew the pod: 10.20.1.1:6443 " "a path open to a pod without the wait only at its start is a warning (decision of run 46)"
has "PASS the wait of a sandbox@n1: " "and the strict proof is the wait of the supervisor"
has "fail=0 infra=0" "and no failure"
section sbstartnowait FAKE_SANDBOX_START=10.20.1.1:6443 FAKE_WAIT=
has "FAIL the wait of a sandbox@n1" "with a supervisor that does not wait the same path fails the probe"
has "fail=1" "by the row of the wait"
echo "== netpol-isolation.sh: the wait of the sandboxes"
section waits
for n in n1 n2; do has "PASS the wait of a sandbox@$n: the network policies hold after 412 ms (before: " "the wait on $n is read from the log of the supervisor's own pod"; done
jq -e '.spec | .nodeName == "n1" and .runtimeClassName == "gvisor" and .serviceAccountName == "ruum-sandbox" and (.containers | length) == 1
  and .containers[0].image == "r/sup@sha256:new" and .containers[0].command[0:4] == ["/ruum-supervisor", "run", "--launch-url", "http://10.96.1.10:8091"]
  and .containers[0].command[4:6] == ["--identity-file", "/ruum/id/none"]' "$S/pod-sandbox-wait-n1" >/dev/null &&
  ok "netpol-isolation: that pod is only the live release's supervisor, without an identity" || bad "netpol-isolation: the pod of the wait has an unexpected shape"
grep -q 'delete pod sandbox-wait-n2 --ignore-not-found --wait=false' "$S/calls" && ok "netpol-isolation: and is deleted at the end" || bad "netpol-isolation: the pod of the wait stays"
section waitfails "FAKE_WAIT=ruum-supervisor: the launch failed: the network policies do not hold for this sandbox after 10 s"
has "FAIL the wait of a sandbox@n1: ruum-supervisor: the launch failed: the network policies do not hold" "policies that do not hold fail"
has "fail=1" "and fail the probe"
section nowait FAKE_WAIT=
has "FAIL the wait of a sandbox@n1: the supervisor of the live release says nothing about the network policies" "a supervisor without the wait fails"
section runlost FAKE_RUN_LOST=1
has "FAIL the wait of a sandbox@n1: its pod was not made" "a pod whose creation has no answer fails"
grep -q 'delete pod sandbox-wait-n1 --ignore-not-found --wait=false' "$S/calls" && ok "netpol-isolation: and is deleted all the same" || bad "netpol-isolation: a pod whose creation has no answer stays"
section nodriver FAKE_SUPERVISOR=
has "SKIP the wait of the sandboxes: the live release does not run the Kubernetes driver" "a release without the driver skips the wait"
section nonodes FAKE_NO_NODES=1
has "FAIL the isolation of sandboxes and builds: the nodes could not be read" "an unread node list fails"
section onenode FAKE_NODES=1
has "FAIL the isolation of sandboxes: one node only" "one node fails (no path to another node)"
section nobuilder FAKE_BUILDER=
has "SKIP the isolation of builds" "a release without the builder skips the builds"
has "PASS sandbox@n1 -> 10.244.1.9:8080 closed" "and still checks the sandboxes"
section nogateway FAKE_NO_GATEWAY=1
has "SKIP the isolation of sandboxes and builds: no ruum-gateway pod" "a release without the app runtime skips the section"

[[ $failed == 0 ]] && echo "netpol-isolation: all passed"
exit "$failed"
