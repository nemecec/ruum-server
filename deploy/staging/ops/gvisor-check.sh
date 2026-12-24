#!/usr/bin/env bash
# The gVisor check of staging (card I-6). In the tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/gvisor-check.sh [--class-only]
#   deploy/staging/tool.sh bash deploy/staging/ops/gvisor-check.sh --supervisor-image ghcr.io/nemecec/ruum-supervisor@sha256:<digest>
#   deploy/staging/tool.sh bash deploy/staging/ops/gvisor-check.sh --from-release   (k8s/apply.sh)
#
# 1. The handler: every node runs the Talos extension gvisor (talosctl get extensions, through the
#    admin tunnel), so containerd knows the handler runsc.
# 2. Unless --class-only (k8s/apply.sh runs that before the runtime class exists): on each node,
#    one pod of the runtime class gvisor in ruum-apps and one control pod without it in ops (the
#    admission rule of ruum-apps refuses a pod without gVisor there: backlog S-83), both
#    restricted, both pinned to the node. The control pod must see the node's kernel
#    (status.nodeInfo.kernelVersion) and the gVisor pod must not: gVisor answers uname with its
#    own kernel. A pod that does not start, or a control pod that does not see the node's
#    kernel, fails the check (no pass on silence, decision 0006 G).
# 3. The admission rules of ruum-apps (k8s/manifests/apps-admission.yaml, backlog S-83 and
#    S-89): server-side dry runs of pods in ruum-apps that must be refused by the policy: without
#    the runtime class, with an automounted token, with another ServiceAccount, with a projected
#    token of another audience or lifetime, with a Secret (a volume, or an environment value),
#    with envFrom, with another init container, with a writable supervisor volume, and with the
#    termination message from the logs. A gVisor pod in the shape of the sandbox supervisor (the
#    init container ruum-supervisor, the read-only volume ruum-bin, the projected token of the
#    audience ruum-supervisor) must pass the dry run (the positive control: the refusals come
#    from the rules, not from another error).
# 4. The Secret rule of ruum-apps (the same file, policy ruum-apps-secrets, backlog S-89): a
#    Secret in ruum-apps is refused, whatever it is (an Opaque one, a service account token
#    Secret).
# 5. The pod read-back (review of I6-20, required change 2): the driver's own sample pod
#    (k8s/sandbox-sample-pod.json, which a test of crates/ruum-runtime holds equal to the
#    driver's pod) as a server-side dry run in ruum-apps. The answer (its name, labels,
#    annotations and spec) goes to $RUUM_STAGING_WORK/sandbox-sample-pod.stored.json and must
#    equal the committed k8s/sandbox-sample-pod.stored.json, which CI holds to the driver's
#    read-back (the test the_api_servers_answer_to_the_sample_pod_passes_the_read_back). A new
#    answer (another Kubernetes release, another admission plugin) fails until it is committed
#    and CI passes with it. The driver is not turned on before this step passes.
# 6. The kubelet's PID limit of every pod (backlog I6-19): each node's kubelet configuration
#    (configz, through the API server's node proxy) has podPidsLimit 4096
#    (talos/patches/cluster.yaml).
# 7. The sandbox supervisor under gVisor (backlog I620-3; docs/STEP3.md "The sandbox supervisor"
#    2): a pod in the driver's shape (k8s/sandbox-sample-pod.json: the init container copies the
#    supervisor of --supervisor-image, the app container runs it as PID 1) whose app is a shell
#    script that tries each way around it. First a server-side dry run (the admission rules
#    admit it), then the pod itself: the launch data (a test value, RLIMIT_NPROC 64) goes to the
#    supervisor's standard input (kubectl attach), and the pod's log (the kubelet's CRI file)
#    must show the value only as "<hidden secret>", the app could not open /proc/1/fd/1,
#    /proc/1/mem or /proc/1/environ (but its own /proc/self/mem: the control), and the app
#    started fewer than 64 processes and threads (all 200 Node.js worker attempts settled, at
#    least one started and at least one was refused, every refusal with EAGAIN while the
#    sandbox's tasks stood at the limit; 40 idle processes hold part of the 64 tasks first, so
#    the few workers that start fit the sample pod's 256 MiB).
#    Last the app sends PID 1 SIGSTOP and SIGKILL: on Linux PID 1 ignores both; gVisor delivers
#    them (backlog I620-15), and then the whole sandbox must end (137) with nothing written after
#    the SIGSTOP in the log. The same script runs on the build server under
#    runsc (crates/ruum-runtime tests/supervisor_sandbox.rs with RUUM_RUNTIME_DRIVER=runsc).
#    Without --supervisor-image (or RUUM_SUPERVISOR_IMAGE) this step FAILS: never a pass on
#    silence. The digest is the one images.yml published for the deployed commit.
#    --from-release (the platform step, k8s/apply.sh; Kimi, run 17, finding 4): the image is the
#    live release's (RUUM_KUBE_SUPERVISOR_IMAGE of deployment ruum/ruum-server, which
#    ops/deploy-chart.sh resolved with its provenance) when that release runs the Kubernetes
#    driver; when it does not (the driver is off, or no release yet), step 7 prints SKIP, not
#    PASS: no sandbox runs, and README "Turning the Kubernetes runtime driver on" step 7 runs it
#    with --supervisor-image before the switch. A release that cannot be read FAILS.
# Not read-only in steps 2 and 7: they create short pods (two per node in ruum-apps and ops, and
# one in ruum-apps) and delete them. Steps 3, 4, 5 and 6 create nothing (dry runs and reads).
# The pods have fixed names: a pod of the same name that an earlier run left behind (its cleanup
# lost with the admin tunnel) is deleted, and read as gone, before the pod is made (card OPS-8).
# A flaky admin tunnel (card OPS-8, ops/kube-read.sh): the reads that decide a check (the nodes,
# the extensions, a pod's phase, its log and exit code, the kubelet's configuration, the answer of
# a dry run) are tried again a few times. A read that keeps failing prints an ERROR line "could
# not read ... (a cluster read, not a check result)" with kubectl's last error, never a FAIL
# about the system.
# Exit 1 on any FAIL; else 2 on any ERROR line (a cluster read failed: run it again); else 0.
set -uo pipefail
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
trap kread_cleanup EXIT
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export TALOSCONFIG="${TALOSCONFIG:-$WORK/talosconfig}"
IMG=busybox:1.37.0
NS=ruum-apps
# The app image of step 7: sh and Node.js (the thread check), the fixture base of the Docker tests
# (crates/ruum-runtime testdata/fixture), pinned by digest.
NODE_IMG=node:22-alpine@sha256:1314fb30ec37592d5845e5a160d522c0e680972aa534549940b8d73bde88481a
SUPERVISOR_IMAGE="${RUUM_SUPERVISOR_IMAGE:-}"
FROM_RELEASE=0
if [[ "${1:-}" == --supervisor-image ]]; then
  SUPERVISOR_IMAGE="${2:-}"
  set -- "${@:3}"
elif [[ "${1:-}" == --from-release ]]; then
  FROM_RELEASE=1
  set -- "${@:2}"
fi
# The control pod without gVisor: not in ruum-apps, whose admission rule refuses it (S-83).
CONTROL_NS=ops
fail=0
readerr=0
pass() { printf 'PASS %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; fail=1; }
# unread WHAT: a cluster read that kept failing (card OPS-8): not a result about the system.
unread() { printf 'ERROR %s (a cluster read, not a check result)\n' "$*"; readerr=1; }
# finish [WHAT]: the summary line and the exit status (1 FAIL, 2 only read errors, 0 passed).
finish() {
  if [[ $fail != 0 ]]; then echo "gvisor check${1:+ ($1)}: FAILED"; exit 1
  elif [[ $readerr != 0 ]]; then echo "gvisor check${1:+ ($1)}: INCOMPLETE (a cluster read failed, not a check result: run it again)"; exit 2
  fi
  echo "gvisor check${1:+ ($1)}: passed"
  exit 0
}

if ! nodes="$(kread --nonempty kubectl get nodes -o jsonpath='{range .items[*]}{.metadata.name}={.status.addresses[?(@.type=="InternalIP")].address}={.status.nodeInfo.kernelVersion}{"\n"}{end}')"; then
  unread "could not read the nodes: $(kread_err)"
  finish
fi

# 1. The extension on every node.
while IFS='=' read -r name ip _; do
  [[ -n "$name" ]] || continue
  if ! ext="$(kread talosctl -n "$ip" get extensions -o json </dev/null)"; then
    unread "could not read the Talos extensions of $name (talosctl through the admin tunnel): $(kread_err)"
  elif jq -es 'any(.[]; (.spec.metadata.name // "" | sub("^siderolabs/"; "")) == "gvisor")' >/dev/null 2>&1 <<<"$ext"; then
    pass "$name runs the Talos extension gvisor"
  else
    bad "$name does not run the Talos extension gvisor (ops/upgrade-talos.sh with the schematic of versions.env)"
  fi
done <<<"$nodes"
if [[ "${1:-}" == --class-only ]]; then
  finish extensions
fi

if ! rclass="$(kread kubectl get runtimeclass gvisor --ignore-not-found -o name)"; then
  unread "could not read the runtime class gvisor: $(kread_err)"
  finish
fi
[[ -n "$rclass" ]] || { bad "no runtime class gvisor (k8s/apply.sh applies k8s/manifests/runtimeclass.yaml)"; finish; }

# pod_spec NODE IMAGE CLASS: the restricted pod of the checks (CLASS empty: no runtime class).
pod_spec() {
  jq -cn --arg node "$1" --arg img "$2" --arg class "$3" '{
    spec: ({
      nodeName: $node,
      restartPolicy: "Never",
      automountServiceAccountToken: false,
      securityContext: { runAsNonRoot: true, runAsUser: 65534, runAsGroup: 65534, seccompProfile: { type: "RuntimeDefault" } },
      tolerations: [{ key: "node-role.kubernetes.io/control-plane", operator: "Exists", effect: "NoSchedule" }],
      containers: [{
        name: "probe", image: $img, command: ["uname", "-r"],
        resources: { requests: { cpu: "10m", memory: "16Mi" }, limits: { memory: "32Mi" } },
        securityContext: { allowPrivilegeEscalation: false, readOnlyRootFilesystem: true, capabilities: { drop: ["ALL"] } }
      }]
    } + (if $class != "" then { runtimeClassName: $class, serviceAccountName: "ruum-sandbox" } else {} end))
  }
  # In ruum-apps: the shape of a sandbox with its supervisor (the admission rules, S-89): the
  # init container ruum-supervisor (here only `true`), the read-only volume ruum-bin and the
  # projected token of the audience ruum-supervisor.
  | if $class != "" then
      .spec.volumes = [{name: "ruum-bin", emptyDir: {medium: "Memory"}},
        {name: "ruum-id", projected: {sources: [{serviceAccountToken: {path: "token", audience: "ruum-supervisor", expirationSeconds: 600}}]}}]
      | .spec.initContainers = [.spec.containers[0] | .name = "ruum-supervisor" | .command = ["true"] | .volumeMounts = [{name: "ruum-bin", mountPath: "/ruum/bin"}]]
      | .spec.containers[0].volumeMounts = [{name: "ruum-bin", mountPath: "/ruum/bin", readOnly: true}, {name: "ruum-id", mountPath: "/ruum/id", readOnly: true}]
    else . end'
}

# drop_pod NS NAME: the cleanup delete of a check pod, not waited for; a lost one is removed by
# pod_gone at the start of the next run.
drop_pod() { kread kubectl -n "$1" delete pod "$2" --ignore-not-found --wait=false >/dev/null || true; }

# run_on NODE NAME [RUNTIMECLASS]: the kernel release that a restricted pod on NODE sees. Without a
# runtime class the pod runs in CONTROL_NS. Exit 1 when the pod was refused or did not end
# Succeeded in 120 s (a result about the node), 2 when a leftover pod could not be removed or a
# read of the cluster kept failing (kread_err says why).
run_on() {
  local node="$1" pod="$2" class="${3:-}" spec ns="$NS" phase rc=0 out
  [[ -n "$class" ]] || ns="$CONTROL_NS"
  spec="$(pod_spec "$node" "$IMG" "$class")"
  pod_gone "$ns" "$pod" || return 2
  if ! out="$(kubectl -n "$ns" run "$pod" --image="$IMG" --restart=Never --overrides="$spec" 2>&1 >/dev/null)"; then
    printf '%s\n' "$out" >"$KREAD_ERR"
    net_error "$out" && return 2
    return 1
  fi
  phase="$(pod_end "$ns" "$pod" 60)" || rc=$?
  if [[ $rc == 0 && "$phase" == Succeeded ]]; then
    out="$(kread --nonempty kubectl -n "$ns" logs "$pod")" || rc=2
  elif [[ $rc == 0 ]]; then
    rc=1
  fi
  drop_pod "$ns" "$pod"
  [[ $rc == 0 ]] || return "$rc"
  printf '%s\n' "$out" | tr -d '\r' | head -n 1
}

# 2. A gVisor pod and a control pod on each node. The nodes at the same time (card OPS-12: one after the
# other took a minute and a half of every release); each pod has the name of its node. node_pods prints the
# lines of one node and, last, its end mark with the two flags: without the mark (the part ended early)
# the node was not checked, which is a FAIL.
node_pods() {
  local name="$1" kernel="$2" rc control sandboxed
  rc=0
  control="$(run_on "$name" "gvisor-check-control-$name" </dev/null)" || rc=$?
  if [[ $rc == 2 ]]; then
    unread "$name: could not run or read the control pod gvisor-check-control-$name: $(kread_err)"
    return
  elif [[ $rc == 0 && -n "$kernel" && "$control" == "$kernel" ]]; then
    pass "$name: a pod without the runtime class sees the node's kernel ($kernel)"
  else
    bad "$name: the control pod saw '${control:-nothing}', not the node's kernel '$kernel'; the check proves nothing on this node"
    return
  fi
  rc=0
  sandboxed="$(run_on "$name" "gvisor-check-runsc-$name" gvisor </dev/null)" || rc=$?
  if [[ $rc == 2 ]]; then
    unread "$name: could not run or read the gVisor pod gvisor-check-runsc-$name: $(kread_err)"
  elif [[ $rc != 0 || -z "$sandboxed" ]]; then
    bad "$name: a pod of the runtime class gvisor did not run (kubectl -n $NS get events)"
  elif [[ "$sandboxed" == "$kernel" ]]; then
    bad "$name: a pod of the runtime class gvisor sees the node's kernel $kernel: it is not in gVisor"
  else
    pass "$name: a pod of the runtime class gvisor sees gVisor's kernel ($sandboxed), not the node's"
  fi
}
parts="$(mktemp -d "${TMPDIR:-/tmp}/gvisor-check.XXXXXX")" || { echo "gvisor-check: cannot make a temporary folder" >&2; exit 1; }
trap 'kread_cleanup; rm -rf "$parts"' EXIT
while IFS='=' read -r name _ kernel; do
  [[ -n "$name" ]] || continue
  (
    KREAD_ERR="$parts/$name.err" # its own last error, not the one of another node
    fail=0 readerr=0
    node_pods "$name" "$kernel"
    printf 'end %s %s\n' "$fail" "$readerr"
  ) </dev/null >"$parts/$name.out" 2>&1 &
done <<<"$nodes"
wait
while IFS='=' read -r name _ _; do
  [[ -n "$name" ]] || continue
  sed '$ { /^end [01] [01]$/d; }' "$parts/$name.out"
  case "$(tail -n 1 "$parts/$name.out")" in
    "end 0 0") ;;
    "end 1 "[01]) fail=1 ;;
    "end 0 1") readerr=1 ;;
    *) bad "$name: the check of its two pods did not end" ;;
  esac
done <<<"$nodes"

# 3. The admission rules of ruum-apps (backlog S-83): dry runs on the API server, nothing is made.
# The pod is labelled as an instance; its own Secret is ruum-i-<that ID without dashes>.
OWN_ID=0190f0f0-0000-7000-8000-000000000001
OWN_SECRET=ruum-i-0190f0f0000070008000000000000001
OTHER_SECRET=ruum-i-0190f0f0000070008000000000000002
# dry_run CLASS [JQ]: the API server's answer to a pod in ruum-apps, changed by the jq filter JQ.
dry_run() {
  local node spec
  node="$(head -n 1 <<<"$nodes" | cut -d= -f1)"
  spec="$(pod_spec "$node" "$IMG" "$1" | jq -c --arg id "$OWN_ID" --arg own "$OWN_SECRET" --arg other "$OTHER_SECRET" "
    {apiVersion: \"v1\", kind: \"Pod\", metadata: {name: \"gvisor-check-admission\", namespace: \"ruum-apps\", labels: {\"ruum.instance\": \$id}}} + .
    | ${2:-.}")"
  kubectl create --dry-run=server -f - -o name <<<"$spec" 2>&1
}
# refused WHAT NEEDLE CLASS [JQ]: the dry run must be refused by the policy with NEEDLE.
refused() {
  local out
  out="$(knet dry_run "$3" "${4:-.}" || true)"
  if net_error "$out"; then
    unread "could not dry-run a pod $1 in ruum-apps: $(tail -n 1 <<<"$out")"
  elif [[ "$out" == *"ruum-apps-gvisor"* && "$out" == *"$2"* ]]; then
    pass "ruum-apps refuses a pod $1 (the admission rule)"
  else
    bad "ruum-apps did not refuse a pod $1 with its admission rule: ${out:-no answer} (k8s/manifests/apps-admission.yaml)"
  fi
}
refused "without the runtime class gvisor" "gVisor only" ""
refused "with an automounted service account token" "no automounted service account token" gvisor '.spec.automountServiceAccountToken = true'
refused "with another ServiceAccount" "ServiceAccount ruum-sandbox only" gvisor '.spec.serviceAccountName = "default"'
refused "with a projected token of the API's audience" "mount only emptyDir" gvisor \
  '.spec.volumes[1].projected.sources[0].serviceAccountToken = {path: "token"}'
refused "with a long-lived supervisor token" "mount only emptyDir" gvisor \
  '.spec.volumes[1].projected.sources[0].serviceAccountToken.expirationSeconds = 86400'
refused "with a second projected volume" "exactly one projected volume" gvisor \
  '.spec.volumes += [.spec.volumes[1] | .name = "ruum-id2"]'
refused "that mounts a Secret" "mount only emptyDir" gvisor \
  '.spec.volumes += [{name: "token", secret: {secretName: $other}}]'
refused "that takes a value of a Secret" "no environment value from another object" gvisor \
  '.spec.containers[0].env = [{name: "X", valueFrom: {secretKeyRef: {name: $other, key: "token"}}}]'
refused "with envFrom" "no envFrom" gvisor '.spec.containers[0].envFrom = [{secretRef: {name: $own}}]'
refused "with another init container" "init container ruum-supervisor" gvisor \
  '.spec.initContainers[0].name = "other"'
refused "without the supervisor's init container" "init container ruum-supervisor" gvisor 'del(.spec.initContainers)'
refused "with a writable supervisor volume" "read-only in every app container" gvisor \
  '.spec.containers[0].volumeMounts[0].readOnly = false'
refused "without the supervisor volume in the app" "read-only in every app container" gvisor \
  '.spec.containers[0].volumeMounts = [.spec.containers[0].volumeMounts[1]]'
refused "with the termination message from the logs" "termination message path" gvisor \
  '.spec.containers[0].terminationMessagePolicy = "FallbackToLogsOnError"'
# The positive control: the shape of a sandbox with its supervisor (the driver's pod, pod.rs).
out="$(knet dry_run gvisor '.' || true)"
if net_error "$out"; then
  unread "could not dry-run the positive control in ruum-apps: $(tail -n 1 <<<"$out")"
elif [[ "$out" == "pod/gvisor-check-admission"* ]]; then
  pass "a restricted gVisor pod in the shape of the sandbox supervisor passes the admission rules (the positive control)"
else
  bad "a restricted gVisor pod in the supervisor's shape did not pass the dry run, so the refusals above prove nothing: ${out:-no answer}"
fi

# 4. The Secret rule of ruum-apps (backlog S-89): dry runs, nothing is made.
# secret_dry_run [JQ]: the API server's answer to a Secret in ruum-apps, changed by JQ.
secret_dry_run() {
  jq -cn --arg id "$OWN_ID" --arg own "$OWN_SECRET" "{apiVersion: \"v1\", kind: \"Secret\", type: \"Opaque\",
    metadata: {name: \$own, namespace: \"ruum-apps\", labels: {\"ruum.instance\": \$id}},
    stringData: {token: \"not-a-secret\"}} | ${1:-.}" | kubectl create --dry-run=server -f - -o name 2>&1
}
# refused_secret WHAT JQ: the dry run must be refused by the Secret policy.
refused_secret() {
  local out
  out="$(knet secret_dry_run "$2" || true)"
  if net_error "$out"; then
    unread "could not dry-run a Secret $1 in ruum-apps: $(tail -n 1 <<<"$out")"
  elif [[ "$out" == *"ruum-apps-secrets"* && "$out" == *"no Secret in ruum-apps"* ]]; then
    pass "ruum-apps refuses a Secret $1 (the Secret rule)"
  else
    bad "ruum-apps did not refuse a Secret $1 with its Secret rule: ${out:-no answer} (k8s/manifests/apps-admission.yaml)"
  fi
}
refused_secret "named for an instance (Opaque)" '.'
refused_secret "of the type kubernetes.io/service-account-token" \
  '.type = "kubernetes.io/service-account-token" | .metadata.annotations = {"kubernetes.io/service-account.name": "ruum-sandbox"}'

# 5. The pod read-back (review of I6-20): the API server's defaults against the driver's check.
K8S="$(cd "$(dirname "${BASH_SOURCE[0]}")/../k8s" && pwd)"
SAMPLE="$K8S/sandbox-sample-pod.json"
COMMITTED="$K8S/sandbox-sample-pod.stored.json"
mkdir -p "$WORK"
LIVE="$WORK/sandbox-sample-pod.stored.json"
NORM='{metadata: ({name: .metadata.name, labels: .metadata.labels} + (if (.metadata.annotations // {}) == {} then {} else {annotations: .metadata.annotations} end)), spec: .spec}'
if answer="$(knet kubectl -n "$NS" create --dry-run=server -o json -f "$SAMPLE")" &&
  jq -S "$NORM" <<<"$answer" >"$LIVE" 2>/dev/null; then
  if [[ -f "$COMMITTED" ]] && [[ "$(jq -S . "$COMMITTED")" == "$(cat "$LIVE")" ]]; then
    pass "the API server stores the driver's sample pod as committed, and CI holds that answer to the driver's read-back"
  else
    bad "the API server's answer to the sample pod is not the committed one: copy $LIVE to deploy/staging/k8s/sandbox-sample-pod.stored.json, commit it, and let CI run the read-back test (the driver stays off until then)"
  fi
elif net_error "$answer"; then
  unread "could not dry-run the driver's sample pod: $(tail -n 1 <<<"$answer")"
else
  bad "the sample pod did not pass the dry run: ${answer:-no answer}"
fi

# 6. The kubelet's PID limit of every pod (backlog I6-19).
while IFS='=' read -r name _ _; do
  [[ -n "$name" ]] || continue
  if ! configz="$(kread --nonempty kubectl get --raw "/api/v1/nodes/$name/proxy/configz")"; then
    unread "$name: could not read the kubelet's configuration (configz): $(kread_err)"
    continue
  fi
  limit="$(jq -r '.kubeletconfig.podPidsLimit // empty' 2>/dev/null <<<"$configz")"
  if [[ "$limit" == 4096 ]]; then
    pass "$name: the kubelet limits every pod to 4096 PIDs (I6-19)"
  else
    bad "$name: the kubelet's podPidsLimit is '${limit:-unset}', not 4096 (talos/patches/cluster.yaml, applied through the admin tunnel)"
  fi
done <<<"$nodes"

# 7. The sandbox supervisor under gVisor (backlog I620-3).
SUP_POD=gvisor-check-supervisor
SUP_PIDS=64
# The app's script (the same checks as crates/ruum-runtime tests/supervisor_sandbox.rs).
read -r -d '' SUP_SCRIPT <<'SH' || true
echo "canary-out-$S"
echo "canary-err-$S" >&2
echo "raw-$S" > /proc/1/fd/1 2>/dev/null && echo fd1-open || echo fd1-refused
( : < /proc/1/mem ) 2>/dev/null && echo mem-open || echo mem-refused
( : < /proc/self/mem ) 2>/dev/null && echo mem-control-open || echo mem-control-refused
cat /proc/1/environ >/dev/null 2>&1 && echo environ-read || echo environ-refused
# 40 idle processes hold 40 of the 64 tasks of RLIMIT_NPROC, so Node.js reaches the limit after a
# few workers: each worker needs about 10 MiB, and the 50 or so that 64 tasks allow do not fit the
# sandbox's 256 MiB (the kernel kills Node.js instead of refusing a thread). No V8 heap limits on
# the workers: a worker that hits one fails for memory, not for the thread limit.
holders=""; n=0; while [ $n -lt 40 ]; do sleep 120 & holders="$holders $!"; n=$((n+1)); done
node -e '
const { Worker } = require("worker_threads");
const fs = require("fs");
let online = 0, failed = 0, eagain = 0;
for (let i = 0; i < 200; i++) {
  let settled = false;
  const settle = (ok, e) => {
    if (settled) return;
    settled = true;
    if (ok) { online++; return; }
    failed++;
    if (e && e.code === "ERR_WORKER_INIT_FAILED" && /EAGAIN/.test(String(e.message))) eagain++;
  };
  try {
    const w = new Worker("setTimeout(() => {}, 60000)", { eval: true });
    w.on("online", () => settle(true));
    w.on("error", (e) => settle(false, e));
    w.on("exit", () => settle(false));
  } catch (e) { settle(false, e); }
}
const start = Date.now();
const wait = setInterval(() => {
  if (online + failed < 200 && Date.now() - start < 30000) return;
  clearInterval(wait);
  console.log("workers=" + online);
  console.log("worker-failures=" + failed);
  console.log("worker-eagain=" + eagain);
  console.log("threads=" + fs.readdirSync("/proc/self/task").length);
  let tasks = 0;
  for (const p of fs.readdirSync("/proc")) {
    if (/^[0-9]+$/.test(p)) { try { tasks += fs.readdirSync("/proc/" + p + "/task").length; } catch (e) {} }
  }
  console.log("tasks=" + tasks);
  process.exit(0);
}, 100);
' 2>/dev/null || echo threads-failed
kill $holders 2>/dev/null; wait 2>/dev/null
# The sleeps outlive the loop (a slow sandbox must not free slots while it forks), then end.
( n=0; while [ $n -lt 200 ]; do sleep 30 & n=$((n+1)); echo "started=$n"; done ) 2>/dev/null | tail -n 1
pkill -x sleep 2>/dev/null
echo done
sleep 1
kill -STOP 1 2>/dev/null
echo "after-stop-$S"
kill -9 1 2>/dev/null
echo "after-kill-$S"
echo signals-ignored
SH
# sup_pod: the driver's sample pod with the checked supervisor and the script's app, no labels of
# the driver (its sweep must not take the pod for one of its own).
sup_pod() {
  jq -c --arg sup "$SUPERVISOR_IMAGE" --arg img "$NODE_IMG" --arg name "$SUP_POD" '
    .metadata = {name: $name, namespace: "ruum-apps", labels: {"app.kubernetes.io/name": "gvisor-check"}}
    | .spec.initContainers[0].image = $sup
    | .spec.containers[0] |= (
        .image = $img
        | .command = ["/ruum/bin/ruum-supervisor", "run", "--launch-stdin", "--token-file", "/var/run/ruum/token"]
        | .stdin = true | .stdinOnce = true
        | del(.readinessProbe, .ports))' "$SAMPLE"
}
# sup_dry_run: the API server's answer to a server-side dry run of the check pod.
sup_dry_run() { sup_pod | kubectl create --dry-run=server -f - -o name 2>&1; }
# --from-release: the live release's supervisor, or SKIP when it has the driver off.
sup_skip=""
if [[ $FROM_RELEASE == 1 ]]; then
  if ! release="$(kread kubectl -n ruum get deployment ruum-server --ignore-not-found -o json)"; then
    SUPERVISOR_IMAGE=""
    sup_skip="unread"
    unread "could not read the live release (deployment ruum/ruum-server), so the supervisor under gVisor (step 7) was not checked: $(kread_err)"
  else
    live_env() { jq -r --arg n "$1" '[.spec.template.spec.containers[].env[]? | select(.name == $n) | .value] | first // empty' <<<"$release"; }
    if [[ -n "$release" && "$(live_env RUUM_RUNTIME_DRIVER)" == kubernetes ]]; then
      SUPERVISOR_IMAGE="$(live_env RUUM_KUBE_SUPERVISOR_IMAGE)"
    else
      sup_skip="the live release has the Kubernetes runtime driver off"
    fi
  fi
fi
if [[ "$sup_skip" == unread ]]; then
  :
elif [[ -n "$sup_skip" ]]; then
  printf 'SKIP %s\n' "the supervisor under gVisor (step 7): $sup_skip; README \"Turning the Kubernetes runtime driver on\" step 7 runs it with --supervisor-image before the switch"
elif [[ ! "$SUPERVISOR_IMAGE" =~ ^ghcr\.io/nemecec/ruum-supervisor@sha256:[0-9a-f]{64}$ ]]; then
  bad "the supervisor protections under gVisor were not checked: give --supervisor-image ghcr.io/nemecec/ruum-supervisor@sha256:<digest> (images.yml, the deployed commit)"
# A leftover pod of the same name goes first, before the dry run too: the API server answers a dry run
# of a name that exists with AlreadyExists (card OPS-12; release run 45, where the attach had lost the
# tunnel and the pod stayed).
elif ! pod_gone "$NS" "$SUP_POD"; then
  unread "could not remove a leftover supervisor check pod $NS/$SUP_POD (the cleanup of an earlier run was lost), so the check did not run: $(kread_err)"
elif ! out="$(knet sup_dry_run)"; then
  if net_error "$out"; then unread "could not dry-run the supervisor check pod: $(tail -n 1 <<<"$out")"
  else bad "the supervisor check pod did not pass the admission rules: $out"; fi
else
  pass "the supervisor check pod in the driver's shape passes the admission rules (dry run)"
  secret="gvisor-check-secret-$RANDOM$RANDOM$RANDOM"
  launch="$(jq -cn --arg script "$SUP_SCRIPT" --arg s "$secret" --argjson pids "$SUP_PIDS" \
    '{v: 1, argv: ["/bin/sh", "-c", $script], env: [["S", $s]], redact: [], pids_limit: $pids}')"
  logs="" code="" phase=""
  # The pod ends Succeeded (Linux semantics: PID 1 ignores the app's SIGKILL) or Failed with 137
  # (gVisor's: the app's SIGKILL ends the sandbox, backlog I620-15). The reads of its phase, log
  # and exit code are tried again on a flaky tunnel, and a read that keeps failing is an ERROR
  # line, not a FAIL (card OPS-8).
  if ! out="$(sup_pod | kubectl create -f - 2>&1 >/dev/null)"; then
    if net_error "$out"; then unread "could not create the supervisor check pod: $(tail -n 1 <<<"$out")"
    else bad "the supervisor check pod was not created: $out"; fi
  else
    rc=0
    pod_ready "$NS" "$SUP_POD" 90 || rc=$?
    if [[ $rc == 2 ]]; then
      unread "could not read whether the supervisor check pod started: $(kread_err)"
    elif [[ $rc != 0 ]]; then
      bad "the supervisor check pod did not start under gVisor in 180 s (kubectl -n $NS get events)"
    elif ! out="$(kubectl -n "$NS" attach -i -c app "$SUP_POD" <<<"$launch" 2>&1 >/dev/null)"; then
      if net_error "$out"; then unread "could not attach to the supervisor check pod to send the launch data: $(tail -n 1 <<<"$out")"
      else bad "the supervisor check pod took no launch data: $out"; fi
    else
      rc=0
      phase="$(pod_end "$NS" "$SUP_POD" 120)" || rc=$?
      if [[ $rc == 2 ]]; then
        unread "could not read the phase of the supervisor check pod: $(kread_err)"
      elif [[ $rc != 0 ]]; then
        bad "the supervisor check pod did not run to its end under gVisor in 240 s (phase ${phase:-unknown}; kubectl -n $NS get events)"
      elif ! logs="$(kread --nonempty kubectl -n "$NS" logs "$SUP_POD" -c app)"; then
        logs=""
        unread "could not read the log of the supervisor check pod, which ended $phase: $(kread_err)"
      elif ! code="$(kread --nonempty kubectl -n "$NS" get pod "$SUP_POD" -o jsonpath='{.status.containerStatuses[0].state.terminated.exitCode}')"; then
        logs="" code=""
        unread "could not read the exit code of the supervisor check pod, which ended $phase: $(kread_err)"
      else
        logs="$(tr -d '\r' <<<"$logs")"
        code="$(tr -d '[:space:]' <<<"$code")"
      fi
    fi
  fi
  drop_pod "$NS" "$SUP_POD"
  if [[ -z "$logs" ]]; then
    : # said above: not created, not started, not ended, or not read
  else
    [[ "$logs" != *"$secret"* && "$logs" == *"canary-out-<hidden secret>"* && "$logs" == *"canary-err-<hidden secret>"* ]] &&
      pass "the supervisor redacts the app's output before the kubelet's log (the CRI canary)" ||
      bad "the pod's log holds the test value or no redacted canary"
    for line in fd1-refused mem-refused environ-refused; do
      grep -qx "$line" <<<"$logs" && pass "under gVisor the app is refused /proc/1 (${line%-refused})" || bad "under gVisor the app was not refused /proc/1 (${line%-refused})"
    done
    # /proc/1/mem is only opened; the app's own /proc/self/mem is the positive control (Kimi,
    # run 17, finding 6).
    grep -qx mem-control-open <<<"$logs" && pass "the app can open its own /proc/self/mem (the control of the /proc/1/mem check)" || bad "the app could not open its own /proc/self/mem: the /proc/1/mem check proves nothing"
    grep -qx "done" <<<"$logs" && pass "the app's checks ran to their end" || bad "the app's checks did not run to their end"
    # The app's SIGSTOP and SIGKILL to PID 1, last (backlog I620-15).
    if grep -qx signals-ignored <<<"$logs"; then
      [[ "$code" == 0 && "$logs" == *"after-kill-<hidden secret>"* ]] &&
        pass "the supervisor (PID 1) ignored the app's SIGSTOP and SIGKILL and went on redacting" || bad "PID 1 ignored the signals but the run did not end cleanly (exit ${code:-none})"
    elif [[ "$code" == 137 && "$logs" != *"after-stop-"* && "$logs" != *"after-kill-"* ]]; then
      pass "the app's SIGKILL to PID 1 ended the whole sandbox, and nothing it wrote after its SIGSTOP reached the log (gVisor semantics, backlog I620-15)"
    else
      bad "after the app's SIGSTOP and SIGKILL to PID 1 the run neither went on nor ended with its supervisor (exit ${code:-none})"
    fi
    started="$(sed -n 's/^started=//p' <<<"$logs")"
    [[ "$started" =~ ^[0-9]+$ && "$started" -lt $SUP_PIDS ]] &&
      pass "under gVisor RLIMIT_NPROC bounds the app's processes ($started started of 200 tried, limit $SUP_PIDS)" || bad "the fork check: '${started:-none}' processes started under RLIMIT_NPROC $SUP_PIDS"
    # Node.js ran, all 200 worker attempts settled, at least one started and at least one was
    # refused (Kimi, run 17, finding 6 and its re-check: no pass when Node.js did not run or
    # the attempts had not settled). Every refusal must be the thread limit's: the worker's
    # thread creation failed with EAGAIN (not a memory or V8 limit, nor an exit), and the
    # sandbox's tasks (all processes and threads in /proc, the 40 holders among them) stand at
    # the limit, at most 8 below it for threads that ended since (Kimi, node22-on review).
    workers="$(sed -n 's/^workers=//p' <<<"$logs")"
    wfail="$(sed -n 's/^worker-failures=//p' <<<"$logs")"
    weagain="$(sed -n 's/^worker-eagain=//p' <<<"$logs")"
    threads="$(sed -n 's/^threads=//p' <<<"$logs")"
    tasks="$(sed -n 's/^tasks=//p' <<<"$logs")"
    if [[ "$workers" =~ ^[0-9]+$ && "$wfail" =~ ^[0-9]+$ && "$weagain" =~ ^[0-9]+$ && "$threads" =~ ^[0-9]+$ && "$tasks" =~ ^[0-9]+$ ]] &&
      ((workers + wfail == 200 && workers >= 1 && wfail >= 1 && weagain == wfail && threads <= SUP_PIDS && tasks <= SUP_PIDS && tasks >= SUP_PIDS - 8)); then
      pass "under gVisor RLIMIT_NPROC bounds the app's threads ($workers of 200 workers started, $wfail refused with EAGAIN, $threads threads, $tasks tasks in the sandbox)"
    else
      bad "the thread check: '${workers:-none}' workers, '${wfail:-none}' refused ('${weagain:-none}' with EAGAIN), '${threads:-none}' threads and '${tasks:-none}' tasks under RLIMIT_NPROC $SUP_PIDS"
    fi
  fi
fi

finish
