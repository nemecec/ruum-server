#!/usr/bin/env bash
# Tests of ops/gvisor-check.sh on a flaky admin tunnel (card OPS-8), offline, with a fake kubectl
# and talosctl. Release run35b (2026-12-17): the supervisor check pod ran to its end, but the
# read of its log went through a dropping tunnel and came back empty, and the check said the pod
# "did not run to its end"; its cleanup delete was lost too, and the next release failed with
# "pods gvisor-check-supervisor already exists". So:
# - a fixed-name check pod that an earlier run left behind is deleted (by name, waited for, read
#   as gone) before the pod is made; one that cannot be removed is an ERROR line (exit 2), and
#   the pod is never created over it;
# - an empty or failed read of the log, the phase or a dry run is tried again, and passes when a
#   later try answers;
# - a read that keeps failing is an ERROR line "could not read ... (a cluster read, not a check
#   result)" with kubectl's error (so release.sh's NET_RE repeats the platform step), exit 2,
#   never a FAIL and never "did not run to its end";
# - a pod that really does not end, and a wrong result, still FAIL (exit 1).
# The fake API server holds the admission rules of ruum-apps as a jq filter (the shape of the
# positive control passes, every other pod is refused with every rule's message). Needs jq.
# Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/gvisor-check.sh"
STORED="$HERE/../k8s/sandbox-sample-pod.stored.json"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
SUP=ghcr.io/nemecec/ruum-supervisor@sha256:$(printf '%064d' 7)

mkdir -p "$TMP/bin"
cat >"$TMP/bin/talosctl" <<'EOF'
#!/usr/bin/env bash
printf 'talosctl %s\n' "$*" >>"$FAKE_STATE/calls"
echo '{"spec":{"metadata":{"name":"siderolabs/gvisor"}}}'
EOF
printf '#!/usr/bin/env bash\nexit 0\n' >"$TMP/bin/sleep"
cat >"$TMP/bin/kubectl" <<'EOF'
#!/usr/bin/env bash
# Fake kubectl for tests/gvisor-check.sh. State in $FAKE_STATE: a file pod-<ns>-<name> per pod.
S="$FAKE_STATE"
printf 'kubectl %s\n' "$*" >>"$S/calls"
NET="Unable to connect to the server: net/http: TLS handshake timeout"
# take KEY: true while the counter FAKE_<KEY> (a number of faults) is not used up.
take() {
  local want n
  want="$(printenv "FAKE_$1")"
  [[ -n "$want" ]] || return 1
  n=$(($(cat "$S/n-$1" 2>/dev/null || echo 0) + 1))
  echo "$n" >"$S/n-$1"
  [[ $n -le $want ]]
}
ns=""
if [[ "$1" == -n ]]; then ns="$2"; shift 2; fi
a="$*"
case "$a" in
  "get nodes -o jsonpath="*) printf '%b' "${FAKE_NODES:-n1=10.0.0.1=6.1.0-talos\n}" ;;
  "get runtimeclass gvisor --ignore-not-found -o name") echo runtimeclass.node.k8s.io/gvisor ;;
  "get --raw /api/v1/nodes/"n[123]"/proxy/configz") echo '{"kubeletconfig":{"podPidsLimit":4096}}' ;;
  "delete pod "*)
    name="$3"
    if [[ "$a" == *"--wait=true"* ]] && take DELETE_FAIL; then echo "$NET" >&2; exit 1; fi
    rm -f "$S/pod-$ns-$name" ;;
  "get pod "*" --ignore-not-found -o name") [[ -f "$S/pod-$ns-$3" ]] && echo "pod/$3"; exit 0 ;;
  "run "*)
    name="$2"
    [[ -f "$S/pod-$ns-$name" ]] && { echo "Error from server (AlreadyExists): pods \"$name\" already exists" >&2; exit 1; }
    touch "$S/pod-$ns-$name" ;;
  "create --dry-run=server -f - -o name")
    doc="$(cat)"
    if take DRY_NET; then echo "$NET"; exit 1; fi
    if [[ "$(jq -r .kind <<<"$doc")" == Secret ]]; then
      echo 'Error from server (Forbidden): secrets is forbidden: ValidatingAdmissionPolicy ruum-apps-secrets denied: no Secret in ruum-apps'; exit 1
    fi
    name="$(jq -r .metadata.name <<<"$doc")"
    # As the API server: a dry run of a name that exists is refused too (release run 45, card OPS-12).
    [[ -f "$S/pod-ruum-apps-$name" ]] && { echo "Error from server (AlreadyExists): pods \"$name\" already exists"; exit 1; }
    [[ "$name" == gvisor-check-supervisor ]] && { echo "pod/$name created (server dry run)"; exit 0; }
    if jq -e '.spec as $s | $s.runtimeClassName == "gvisor" and $s.automountServiceAccountToken == false
        and $s.serviceAccountName == "ruum-sandbox" and ($s.volumes | length) == 2
        and $s.volumes[1].projected.sources[0].serviceAccountToken == {path: "token", audience: "ruum-supervisor", expirationSeconds: 600}
        and (($s.initContainers // []) | length) == 1 and $s.initContainers[0].name == "ruum-supervisor"
        and $s.containers[0].volumeMounts == [{name: "ruum-bin", mountPath: "/ruum/bin", readOnly: true}, {name: "ruum-id", mountPath: "/ruum/id", readOnly: true}]
        and $s.containers[0].env == null and $s.containers[0].envFrom == null and $s.containers[0].terminationMessagePolicy == null' >/dev/null <<<"$doc"; then
      echo "pod/$name created (server dry run)"
    else
      echo "The pods \"$name\" is invalid: ValidatingAdmissionPolicy ruum-apps-gvisor denied: gVisor only; no automounted service account token; ServiceAccount ruum-sandbox only; mount only emptyDir; exactly one projected volume; no environment value from another object; no envFrom; init container ruum-supervisor; read-only in every app container; termination message path"
      exit 1
    fi ;;
  "create --dry-run=server -o json -f "*) cat "$FAKE_STORED" ;;
  "create -f -")
    doc="$(cat)"
    name="$(jq -r .metadata.name <<<"$doc")"
    ns="$(jq -r .metadata.namespace <<<"$doc")"
    [[ -f "$S/pod-$ns-$name" ]] && { echo "Error from server (AlreadyExists): pods \"$name\" already exists" >&2; exit 1; }
    touch "$S/pod-$ns-$name" ;;
  "attach -i -c app gvisor-check-supervisor") cat >/dev/null ;;
  "get pod gvisor-check-supervisor -o jsonpath={.status.phase} {.status.conditions"*) echo "Running True" ;;
  "get pod gvisor-check-supervisor -o jsonpath={.status.phase}")
    if take PHASE_FAIL; then echo "http2: client connection lost" >&2; exit 1; fi
    echo "${FAKE_SUP_PHASE:-Failed}" ;;
  "get pod gvisor-check-supervisor -o jsonpath={.status.containerStatuses[0].state.terminated.exitCode}")
    if take CODE_FAIL; then echo "$NET" >&2; exit 1; fi
    echo "${FAKE_SUP_CODE:-137}" ;;
  "get pod gvisor-check-control-"*" -o jsonpath={.status.phase}")
    # FAKE_TOGETHER: a control pod ends only when that many control pods were there at the same time.
    seen="$(ls "$S" | grep -c '^pod-ops-gvisor-check-control-')"
    [[ "$seen" -lt "${FAKE_TOGETHER:-1}" ]] || touch "$S/together"
    [[ -z "${FAKE_TOGETHER:-}" || -f "$S/together" ]] && echo Succeeded || { /bin/sleep 0.05; echo Running; } ;;
  "get pod "*" -o jsonpath={.status.phase}") echo Succeeded ;;
  "logs gvisor-check-supervisor -c app")
    if take LOGS_FAIL; then echo "$NET" >&2; exit 1; fi
    if take LOGS_EMPTY; then exit 0; fi
    cat "$S/sup-log" ;;
  "logs gvisor-check-control-"n[123]) echo "6.1.0-talos" ;;
  "logs gvisor-check-runsc-n3") echo "${FAKE_RUNSC_N3:-4.4.0}" ;;
  "logs gvisor-check-runsc-"n[12]) echo "${FAKE_RUNSC_KERNEL:-4.4.0}" ;;
  *) echo "fake kubectl: unexpected -n $ns $a" >&2; exit 9 ;;
esac
EOF
chmod +x "$TMP/bin/"*

# The supervisor check's log under gVisor (the app's SIGKILL ended the sandbox: exit 137).
GOOD_LOG='canary-out-<hidden secret>
canary-err-<hidden secret>
fd1-refused
mem-refused
mem-control-open
environ-refused
workers=5
worker-failures=195
worker-eagain=195
threads=12
tasks=60
started=30
done'

# check NAME [VAR=VALUE...]: runs the check in a fresh state; $OUT, $RC, $S. A file
# $TMP/pre-<NAME> runs first in the state (for leftovers).
check() {
  local name="$1"
  shift
  S="$TMP/$name"
  mkdir -p "$S/work"
  printf '%s\n' "$GOOD_LOG" >"$S/sup-log"
  [[ ! -f "$TMP/pre-$name" ]] || (cd "$S" && bash "$TMP/pre-$name")
  RC=0
  OUT="$(env PATH="$TMP/bin:$PATH" FAKE_STATE="$S" FAKE_STORED="$STORED" RUUM_STAGING_WORK="$S/work" \
    TALOSCONFIG=/dev/null KUBE_READ_PAUSE=0 KUBE_POLL=0 "$@" bash "$CHECK" --supervisor-image "$SUP" 2>&1)" || RC=$?
}
code() { [[ $RC == "$1" ]] && ok "gvisor-check: $2" || { bad "gvisor-check: $2 (exit $RC, want $1)"; sed 's/^/     /' <<<"$OUT" | tail -20; }; }
has() { [[ "$OUT" == *"$1"* ]] && ok "gvisor-check: $2" || { bad "gvisor-check: $2 (no '$1')"; sed 's/^/     /' <<<"$OUT" | tail -20; }; }
hasnt() { [[ "$OUT" != *"$1"* ]] && ok "gvisor-check: $2" || { bad "gvisor-check: $2 ('$1' in the output)"; grep -F -- "$1" <<<"$OUT" | head -5 | sed 's/^/     /'; }; }
calls() { grep -c -- "$1" "$S/calls"; }
# order A B DESCRIPTION: the first call with A comes before the first call with B.
order() {
  local a b
  a="$(grep -nF -- "$1" "$S/calls" | head -n 1 | cut -d: -f1)"
  b="$(grep -nF -- "$2" "$S/calls" | head -n 1 | cut -d: -f1)"
  [[ -n "$a" && -n "$b" && $a -lt $b ]] && ok "gvisor-check: $3" || bad "gvisor-check: $3 ($1 at ${a:-none}, $2 at ${b:-none})"
}

echo "== gvisor-check.sh: every read answers"
check good
code 0 "a clean run passes"
has "gvisor check: passed" "says passed"
hasnt "FAIL" "no FAIL line"
hasnt "ERROR" "no ERROR line"
has "PASS the app's SIGKILL to PID 1 ended the whole sandbox" "the supervisor checks ran on the log"
[[ "$(grep -c '^PASS ruum-apps refuses a pod' <<<"$OUT")" == 14 ]] &&
  ok "gvisor-check: the fake admission rules refuse all 14 pod variants" || bad "gvisor-check: $(grep -c '^PASS ruum-apps refuses a pod' <<<"$OUT") pod refusals, want 14"
order "-n ruum-apps delete pod gvisor-check-supervisor --ignore-not-found --wait=true" "-n ruum-apps get pod gvisor-check-supervisor --ignore-not-found -o name" "the supervisor pod's delete is waited for and read back"
order "-n ruum-apps get pod gvisor-check-supervisor --ignore-not-found -o name" "kubectl create -f -" "the supervisor pod is read as gone before it is created"
order "-n ops delete pod gvisor-check-control-n1 --ignore-not-found --wait=true" "-n ops run gvisor-check-control-n1" "the control pod is deleted by name before it is made"
order "-n ruum-apps delete pod gvisor-check-runsc-n1 --ignore-not-found --wait=true" "-n ruum-apps run gvisor-check-runsc-n1" "the gVisor pod is deleted by name before it is made"
grep -qF -- "-n ruum-apps delete pod gvisor-check-supervisor --ignore-not-found --wait=false" "$S/calls" &&
  ok "gvisor-check: the supervisor pod is deleted after the check" || bad "gvisor-check: no cleanup delete of the supervisor pod"

echo "== gvisor-check.sh: leftovers of a run whose cleanup was lost (run35b)"
printf 'touch pod-ruum-apps-gvisor-check-supervisor pod-ops-gvisor-check-control-n1 pod-ruum-apps-gvisor-check-runsc-n1\n' >"$TMP/pre-leftover"
check leftover
code 0 "leftover check pods are removed and the check passes"
hasnt "already exists" "no 'already exists'"
printf 'touch pod-ruum-apps-gvisor-check-supervisor\n' >"$TMP/pre-stuck"
check stuck FAKE_DELETE_FAIL=99
code 2 "a leftover supervisor pod that cannot be removed is a read error (exit 2), not a FAIL"
has "ERROR could not remove a leftover supervisor check pod ruum-apps/gvisor-check-supervisor (the cleanup of an earlier run was lost), so the check did not run: Unable to connect to the server: net/http: TLS handshake timeout (a cluster read, not a check result)" "names the leftover pod and kubectl's error"
hasnt "FAIL" "no FAIL line"
[[ "$(calls 'kubectl create -f -')" == 0 ]] && ok "gvisor-check: the pod is not created over the leftover" || bad "gvisor-check: created over the leftover"
has "gvisor check: INCOMPLETE" "the summary says incomplete"
check stuckonce FAKE_DELETE_FAIL=2
code 0 "two lost deletes in a row are retried and the check passes"

echo "== gvisor-check.sh: the nodes at the same time (card OPS-12)"
N3='n1=10.0.0.1=6.1.0-talos\nn2=10.0.0.2=6.1.0-talos\nn3=10.0.0.3=6.1.0-talos\n'
check three FAKE_NODES="$N3" FAKE_TOGETHER=3
code 0 "the pods of three nodes run at the same time"
[[ "$(grep -oE "^PASS n[123]: a pod (without|of) the runtime class" <<<"$OUT" | cut -c6-7 | tr '\n' ' ')" == "n1 n1 n2 n2 n3 n3 " ]] &&
  ok "gvisor-check: every node has its two lines, in the order of the nodes" || bad "gvisor-check: the lines of three nodes: $(grep -E '^PASS n[123]: a pod' <<<"$OUT")"
hasnt "end 0 0" "no mark of a part in the output"
check threebad FAKE_NODES="$N3" FAKE_RUNSC_N3=6.1.0-talos
code 1 "a wrong kernel on the last of three nodes fails the check"
has "FAIL n3: a pod of the runtime class gvisor sees the node's kernel" "names the node"
printf 'touch pod-ops-gvisor-check-control-n%s\n' 1 2 3 >"$TMP/pre-threenet"
check threenet FAKE_NODES="$N3" FAKE_DELETE_FAIL=999
code 2 "a node whose pods cannot be made is a read error, never a pass"
[[ "$(grep -c '^ERROR n[123]: could not run or read the control pod' <<<"$OUT")" == 3 ]] && ok "gvisor-check: each node says so" || bad "gvisor-check: $OUT"

echo "== gvisor-check.sh: the log read through a dropping tunnel (run35b)"
check emptylog FAKE_LOGS_EMPTY=2
code 0 "an empty log read twice, then the log: the check passes"
[[ "$(calls 'logs gvisor-check-supervisor -c app')" == 3 ]] && ok "gvisor-check: the log was read three times" || bad "gvisor-check: $(calls 'logs gvisor-check-supervisor -c app') log reads, want 3"
check faillog FAKE_LOGS_FAIL=3
code 0 "three failed log reads, then the log: the check passes"
check nolog FAKE_LOGS_FAIL=99
code 2 "a log read that keeps failing is a read error (exit 2)"
has "ERROR could not read the log of the supervisor check pod, which ended Failed: Unable to connect to the server: net/http: TLS handshake timeout (a cluster read, not a check result)" "says it could not read the log, with kubectl's error"
hasnt "did not run to its end" "never 'did not run to its end'"
hasnt "FAIL" "no FAIL line"
[[ "$(calls 'logs gvisor-check-supervisor -c app')" == 4 ]] && ok "gvisor-check: the log read is bounded (4 tries)" || bad "gvisor-check: $(calls 'logs gvisor-check-supervisor -c app') log reads, want 4"
grep -Eiq 'TLS handshake timeout' <<<"$OUT" && ok "gvisor-check: the output has the network error release.sh repeats the platform step on" || bad "gvisor-check: no network error in the output"
check emptyalways FAKE_LOGS_EMPTY=99
code 2 "a log that stays empty is a read error (exit 2)"
has "ERROR could not read the log of the supervisor check pod, which ended Failed: kubectl answered nothing" "says the log read answered nothing"
check nocode FAKE_CODE_FAIL=99
code 2 "an exit code that cannot be read is a read error"
has "could not read the exit code of the supervisor check pod" "names the exit code"

echo "== gvisor-check.sh: the phase and the dry runs through a dropping tunnel"
check phaseblip FAKE_PHASE_FAIL=6
code 0 "failed phase reads do not end the wait"
check dryblip FAKE_DRY_NET=2
code 0 "a dry run answered with a network error is run again"
check drydown FAKE_DRY_NET=999
code 2 "dry runs that keep failing on the network are read errors, not refusals that failed"
has "ERROR could not dry-run a pod without the runtime class gvisor in ruum-apps: Unable to connect to the server" "names the dry run and the error"
hasnt "FAIL" "no FAIL line"

echo "== gvisor-check.sh: real failures still fail"
check noend FAKE_SUP_PHASE=Running
code 1 "a pod that does not end in time fails"
has "FAIL the supervisor check pod did not run to its end under gVisor in 240 s (phase Running" "says it did not run to its end, with the phase"
hasnt "ERROR" "not a read error"
printf 'sed -i.bak s/^fd1-refused$/fd1-open/ sup-log\n' >"$TMP/pre-fd1open"
check fd1open
code 1 "a wrong result fails"
has "FAIL under gVisor the app was not refused /proc/1 (fd1)" "names the wrong result"
check failedanddown FAKE_RUNSC_KERNEL=6.1.0-talos FAKE_DRY_NET=999
code 1 "a FAIL next to read errors exits 1"
has "FAIL n1: a pod of the runtime class gvisor sees the node's kernel" "the FAIL is there"
has "gvisor check: FAILED" "the summary says failed"

[[ $failed == 0 ]] && echo "gvisor-check: all passed"
exit "$failed"
