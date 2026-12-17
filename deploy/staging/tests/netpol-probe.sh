#!/usr/bin/env bash
# Tests of ops/netpol-probe.sh (card REL-2), offline, with a fake kubectl: a probe whose output
# lacks an answer (the admin tunnel dropped: "Unable to connect to the server: EOF", or a probe pod
# that printed nothing) runs again a bounded number of times; a path still without an answer is an
# INFRA line (exit 2), never a policy result; only a wrong answer is a FAIL (exit 1), also a wrong
# answer in a try that lost the tunnel half way and was answered right by a later try.
# The fake kubectl runs the probe's own shell line with a fake nc that answers from a list of open
# paths (the policy of networkpolicies.yaml for the unknown pod, ruum-server and the edge). The
# release has no gateway and no registry here, so the probe skips those parts.
# Needs jq. Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROBE="$HERE/../ops/netpol-probe.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

mkdir -p "$TMP/bin"
cat >"$TMP/bin/kubectl" <<'EOF'
#!/usr/bin/env bash
# Fake kubectl for tests/netpol-probe.sh. State in $FAKE_STATE.
S="$FAKE_STATE"
printf 'kubectl %s\n' "$*" >>"$S/calls"
ns=""
if [[ "$1" == -n ]]; then ns="$2"; shift 2; fi
# answer WHO CMD: runs the probe's shell line with a fake nc, unless a fault is set for WHO.
answer() {
  local who="$1" cmd="$2" n
  n=$(($(cat "$S/n-answers" 2>/dev/null || echo 0) + 1))
  echo "$n" >"$S/n-answers"
  echo "$who" >>"$S/answered"
  if [[ $n -le ${FAKE_DROP_N:-0} || "$who" == "${FAKE_DROP_WHO:-}" ]]; then
    echo "Unable to connect to the server: EOF" >&2
    exit 1
  fi
  [[ "$who" != "${FAKE_SILENT_WHO:-}" ]] || exit 0
  # FAKE_PARTIAL_WHO's first probe answers with FAKE_PARTIAL_OPEN also open, prints only its first
  # FAKE_PARTIAL_LINES answers and then loses the tunnel.
  if [[ "$who" == "${FAKE_PARTIAL_WHO:-}" && ! -e "$S/partial-done" ]]; then
    touch "$S/partial-done"
    { cat "$S/open"; echo "$FAKE_PARTIAL_OPEN"; } >"$S/open-partial"
    WHO="$who" OPEN="$S/open-partial" bash -c 'nc() { grep -qxF "$WHO $4:$5" "$OPEN"; }; '"$cmd" | head -n "${FAKE_PARTIAL_LINES:-1}"
    echo "Unable to connect to the server: EOF" >&2
    exit 1
  fi
  WHO="$who" OPEN="$S/open" bash -c 'nc() { grep -qxF "$WHO $4:$5" "$OPEN"; }; '"$cmd"
}
case "$1 $2" in
  "create namespace" | "label namespace" | "delete namespace" | "delete pod") exit 0 ;;
  "get pods")
    case "$*" in
      *app=ruum-server*) echo -n ruum-server-0 ;;
      *app=ruum-edge*) echo -n ruum-edge-0 ;;
      *app=ruum-gateway*) ;; # no app runtime in this release
      *) echo "fake kubectl: unexpected $*" >&2; exit 9 ;;
    esac ;;
  "get service") ;; # no registry Service (--ignore-not-found prints nothing)
  "get pod")
    # pod_gone's read-back of a fixed-name probe pod (card OPS-8): FAKE_LEFTOVER stays.
    if [[ "$*" == *"--ignore-not-found -o name"* ]]; then
      [[ "$3" == "${FAKE_LEFTOVER:-}" ]] && echo "pod/$3"
      exit 0
    fi
    echo -n Completed ;;
  run\ *)
    overrides="$(sed -n 's/^--overrides=//p' < <(printf '%s\n' "$@"))"
    answer unknown "$(jq -r '.spec.containers[0].command[2]' <<<"$overrides")" ;;
  debug\ *)
    pod="$2" name=""
    while [[ $# -gt 0 && "$1" != -- ]]; do [[ "$1" == -c ]] && name="$2"; shift; done
    printf '%s\n' "$4" >"$S/cmd-$name"
    echo "${pod%-0}" >"$S/who-$name" ;;
  logs\ *)
    name="$4"
    answer "$(cat "$S/who-$name")" "$(cat "$S/cmd-$name")" ;;
  *) echo "fake kubectl: unexpected $*" >&2; exit 9 ;;
esac
EOF
chmod +x "$TMP/bin/kubectl"

# The open paths of the policy; every other path of the probe is closed.
OPEN_PATHS='ruum-server pg-rw.data.svc.cluster.local:5432
ruum-server spicedb.authz.svc.cluster.local:8443
ruum-server nats.nats.svc.cluster.local:4222
ruum-server mailpit.ops.svc.cluster.local:1025
ruum-edge ruum-server.ruum.svc.cluster.local:8491
ruum-edge ruum-server-internal.ruum.svc.cluster.local:8493
ruum-edge zitadel.auth.svc.cluster.local:8080'

# probe NAME [VAR=VALUE...] [-- EXTRA_OPEN_LINE]: runs the probe in a fresh state; $OUT, $RC, $S.
probe() {
  local name="$1" extra=""
  shift
  S="$TMP/$name"
  mkdir -p "$S"
  local envs=()
  while [[ $# -gt 0 && "$1" != -- ]]; do envs+=("$1"); shift; done
  [[ $# -gt 0 ]] && { shift; extra="$1"; }
  printf '%s\n' "$OPEN_PATHS" >"$S/open"
  [[ -z "$extra" ]] || printf '%s\n' "$extra" >>"$S/open"
  RC=0
  OUT="$(env PATH="$TMP/bin:$PATH" FAKE_STATE="$S" NETPOL_PROBE_PAUSE=0 KUBE_READ_PAUSE=0 ${envs[@]+"${envs[@]}"} bash "$PROBE" 2>&1)" || RC=$?
}
code() { [[ $RC == "$1" ]] && ok "netpol-probe: $2" || { bad "netpol-probe: $2 (exit $RC, want $1)"; sed 's/^/     /' <<<"$OUT" | tail -15; }; }
has() { [[ "$OUT" == *"$1"* ]] && ok "netpol-probe: $2" || { bad "netpol-probe: $2 (no '$1')"; sed 's/^/     /' <<<"$OUT" | tail -15; }; }
hasnt() { [[ "$OUT" != *"$1"* ]] && ok "netpol-probe: $2" || { bad "netpol-probe: $2 ('$1' in the output)"; grep -F -- "$1" <<<"$OUT" | head -5 | sed 's/^/     /'; }; }
count() { grep -c -- "$1" <<<"$OUT"; }

echo "== netpol-probe.sh: every path answers as the policy says"
probe good
code 0 "all paths as expected exit 0"
has "netpol probe: all paths as expected" "says all paths are as expected"
[[ "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: 23 paths pass (9 unknown pod, 7 ruum-server, 7 edge)" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 23"
hasnt "RETRY" "no retry when every probe answers"
hasnt "INFRA" "no INFRA line when every probe answers"

echo "== netpol-probe.sh: the tunnel drops for a moment"
probe blip FAKE_DROP_N=2
code 0 "a tunnel error on the first two probes is retried and the probe passes"
has "RETRY pod_probe probe -: 9 of 9 paths without an answer (try 1 of 3): Unable to connect to the server: EOF" "names the retried probe and the tunnel error"
[[ "$(count '^RETRY ')" == 2 ]] && ok "netpol-probe: two retries for two dropped probes" || bad "netpol-probe: $(count '^RETRY ') retries, want 2"
[[ "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: every path passes after the retries" || bad "netpol-probe: $(count '^PASS ') PASS lines after the retries, want 23"
hasnt "got 'nothing'" "no path reads as 'nothing'"

echo "== netpol-probe.sh: the tunnel stays down for one pod's probe"
probe down FAKE_DROP_WHO=ruum-edge
code 2 "paths without an answer after the retries exit 2 (an infrastructure error), not 1"
[[ "$(count '^INFRA edge -> ')" == 7 ]] && ok "netpol-probe: every edge path is an INFRA line" || bad "netpol-probe: $(count '^INFRA edge -> ') INFRA edge lines, want 7"
has "INFRA edge -> ruum-server.ruum.svc.cluster.local:8491: no answer after 3 tries (not a policy result): Unable to connect to the server: EOF" "the INFRA line names the tunnel error"
hasnt "FAIL" "no FAIL line without a wrong answer"
has "netpol probe: INCOMPLETE" "the summary says incomplete, not failed"
[[ "$(grep -cx ruum-edge "$S/answered")" == 3 ]] && ok "netpol-probe: the edge probe ran three times (bounded)" || bad "netpol-probe: the edge probe ran $(grep -cx ruum-edge "$S/answered") times, want 3"
[[ "$(count '^PASS ')" == 16 ]] && ok "netpol-probe: the other paths still pass" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 16"

echo "== netpol-probe.sh: a probe pod prints nothing"
probe silent FAKE_SILENT_WHO=unknown NETPOL_PROBE_TRIES=2
code 2 "a probe pod without output is an infrastructure error (exit 2)"
has "INFRA unknown-pod -> pg-rw.data.svc.cluster.local:5432: no answer after 2 tries (not a policy result): the probe printed no answer and no error" "says the probe printed nothing"
[[ "$(grep -cx unknown "$S/answered")" == 2 ]] && ok "netpol-probe: NETPOL_PROBE_TRIES bounds the tries" || bad "netpol-probe: the unknown pod's probe ran $(grep -cx unknown "$S/answered") times, want 2"

echo "== netpol-probe.sh: a wrong answer"
probe wrong -- 'unknown nats.nats.svc.cluster.local:4222'
code 1 "a wrong answer exits 1"
has "FAIL unknown-pod -> nats.nats.svc.cluster.local:4222: got 'open' (try 1), want closed" "names the wrong path"
has "netpol probe: FAILED" "the summary says failed"
hasnt "RETRY" "a complete answer is not retried, also when it is wrong"
probe wrongdown FAKE_DROP_WHO=ruum-edge -- 'ruum-server zitadel.auth.svc.cluster.local:8080'
code 1 "a wrong answer next to an infrastructure error exits 1"
has "FAIL ruum-server -> zitadel.auth.svc.cluster.local:8080: got 'open' (try 1), want closed" "the wrong answer is a FAIL line"
has "INFRA edge -> " "the unanswered paths stay INFRA lines"

echo "== netpol-probe.sh: a wrong answer in a try that lost the tunnel half way (review of REL-2)"
probe partialwrong FAKE_PARTIAL_WHO=unknown FAKE_PARTIAL_LINES=2 FAKE_PARTIAL_OPEN='unknown pg-rw.data.svc.cluster.local:5432'
code 1 "a wrong answer of a broken try exits 1, though the next try answers right"
has "FAIL unknown-pod -> pg-rw.data.svc.cluster.local:5432: got 'open' (try 1), want closed" "the wrong answer of try 1 is a FAIL line"
has "RETRY pod_probe probe -: 7 of 9 paths without an answer (try 1 of 3): Unable to connect to the server: EOF" "the broken try was retried"
[[ "$(count '^RETRY ')" == 1 ]] && ok "netpol-probe: one retry" || bad "netpol-probe: $(count '^RETRY ') retries, want 1"
has "PASS unknown-pod -> spicedb.authz.svc.cluster.local:8443 closed" "a path answered right in both tries passes"
hasnt "INFRA" "no INFRA line: every path got an answer"
has "netpol probe: FAILED" "the summary says failed"
probe partialright FAKE_PARTIAL_WHO=unknown FAKE_PARTIAL_LINES=4 FAKE_PARTIAL_OPEN='unknown nowhere:1'
code 0 "a broken try with right answers and a complete retry pass"
[[ "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: every path passes" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 23"
probe partiallast FAKE_PARTIAL_WHO=unknown FAKE_PARTIAL_LINES=1 FAKE_PARTIAL_OPEN='unknown pg-rw.data.svc.cluster.local:5432' NETPOL_PROBE_TRIES=2
code 1 "a wrong answer in try 1 of 2 fails, though the last try answers right"

echo "== netpol-probe.sh: a leftover probe pod (card OPS-8)"
probe leftover
grep -qE '^kubectl -n netpol-probe delete pod probe --ignore-not-found --wait=true' "$S/calls" &&
  grep -qE '^kubectl -n netpol-probe get pod probe --ignore-not-found -o name' "$S/calls" &&
  ok "netpol-probe: the fixed-name probe pod is deleted, waited for and read as gone before it runs" || bad "netpol-probe: no delete and read-back of the probe pod"
probe stuck FAKE_LEFTOVER=probe NETPOL_PROBE_TRIES=2 KUBE_READ_TRIES=2
code 2 "a leftover probe pod that stays is an infrastructure error (exit 2), not a policy result"
has "INFRA unknown-pod -> pg-rw.data.svc.cluster.local:5432: no answer after 2 tries (not a policy result): could not remove a leftover probe pod netpol-probe/probe: the pod netpol-probe/probe is still there after its delete" "names the leftover pod"
hasnt "FAIL" "no FAIL line"
[[ "$(cat "$S/answered" 2>/dev/null | grep -cx unknown)" == 0 ]] && ok "netpol-probe: the probe does not run over the leftover" || bad "netpol-probe: the probe ran over the leftover"

echo "== netpol-probe.sh: settings"
probe badtries NETPOL_PROBE_TRIES=0
code 64 "NETPOL_PROBE_TRIES=0 is refused (a usage error, exit 64)"
[[ ! -s "$S/calls" ]] && ok "netpol-probe: nothing runs with a bad setting" || bad "netpol-probe: kubectl ran with a bad setting"

[[ $failed == 0 ]] && echo "netpol-probe: all passed"
exit "$failed"
