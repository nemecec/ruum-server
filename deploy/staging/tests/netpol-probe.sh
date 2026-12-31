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
# The clock moves only when somebody sleeps: the waiting for room ends by the clock.
printf '#!/usr/bin/env bash\necho $(($(cat "$FAKE_STATE/clock" 2>/dev/null || echo 0) + $1)) >"$FAKE_STATE/clock"\n# FAKE_RUN_LATE: its pod appears in the pause of 7 s between two tries, or in the 60 s before the last look.\nif [[ ($1 == 7 || $1 == 60) && -e "$FAKE_STATE/late" ]]; then mv "$FAKE_STATE/late" "$FAKE_STATE/made-$(cat "$FAKE_STATE/late")"; fi\n' >"$TMP/bin/sleep"
printf '#!/usr/bin/env bash\necho $((1000 + $(cat "$FAKE_STATE/clock" 2>/dev/null || echo 0)))\n' >"$TMP/bin/date"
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
is_no_room() {
  local pod="$1" runs
  [[ "$pod" == ${FAKE_NO_ROOM_POD:-} ]] || return 1 # a pattern
  runs="$(cat "$S/runs-$pod" 2>/dev/null || echo 1)"
  [[ "${FAKE_NO_ROOM_N:-0}" == 0 || "$runs" -le "${FAKE_NO_ROOM_N:-0}" ]]
}
no_room_json() {
  local reason="${FAKE_NO_ROOM_REASON:-Unschedulable}"
  local msg="${FAKE_NO_ROOM_MSG:-0/3 nodes are available: 3 Insufficient cpu.}"
  if [[ "$reason" == Unschedulable ]]; then
    jq -nc --arg m "$msg" '{status:{phase:"Pending",conditions:[{type:"PodScheduled",status:"False",reason:"Unschedulable",message:$m}]}}'
  else
    jq -nc --arg r "$reason" --arg m "$msg" '{status:{phase:"Failed",reason:$r,message:$m}}'
  fi
}
case "$1 $2" in
  "create namespace" | "label namespace" | "delete namespace")
    # FAKE_NS_STUCK: the namespace of the run before stays. FAKE_NS_REFUSED: this verb fails.
    if [[ "$1" == delete && "$*" == *--wait=true* && -n "${FAKE_NS_STUCK:-}" ]]; then echo "error: timed out waiting for the condition on namespaces/netpol-probe" >&2; exit 1; fi
    if [[ "$1" == "${FAKE_NS_REFUSED:-}" ]]; then echo "Error from server (Forbidden): namespaces is forbidden" >&2; exit 1; fi
    exit 0 ;;
  "delete pod") rm -f "$S/made-$3"; exit 0 ;;
  "get pods")
    case "$*" in
      # FAKE_ENDING: a pod of this namespace ends until the clock is at FAKE_ENDING_UNTIL.
      *"-o json")
        if [[ "$ns" == "${FAKE_ENDING:-}" && "$(cat "$S/clock" 2>/dev/null || echo 0)" -lt "${FAKE_ENDING_UNTIL:-0}" ]]; then
          echo '{"items":[{"metadata":{"name":"old-1","deletionTimestamp":"2026-12-30T00:00:00Z"}},{"metadata":{"name":"new-1"}}]}'
        elif [[ "$ns" == "${FAKE_PODS_UNREAD:-}" ]]; then echo "Unable to connect to the server: EOF" >&2; exit 1
        else echo '{"items":[{"metadata":{"name":"new-1"}}]}'; fi ;;
      *app=ruum-server*) echo -n ruum-server-0 ;;
      *app=ruum-edge*) echo -n ruum-edge-0 ;;
      *app=ruum-gateway*) # no app runtime in this release
        if [[ -n "${FAKE_GATEWAY_UNREAD:-}" ]]; then echo "Unable to connect to the server: EOF" >&2; exit 1; fi ;;
      *) echo "fake kubectl: unexpected $*" >&2; exit 9 ;;
    esac ;;
  "get service") ;; # no registry Service (--ignore-not-found prints nothing)
  "get pod")
    # FAKE_POD_UNREAD: no read of this pod works until its second creation.
    if [[ "$3" == "${FAKE_POD_UNREAD:-}" && "$(cat "$S/runs-$3" 2>/dev/null)" == 1 ]]; then echo "Unable to connect to the server: EOF" >&2; exit 1; fi
    # pod_gone's read-back of a fixed-name probe pod (card OPS-8): FAKE_LEFTOVER stays.
    if [[ "$*" == *"--ignore-not-found -o name"* ]]; then
      # FAKE_STAYS cannot be removed once it was made.
      # A pod whose creation was lost is there until its delete.
      # FAKE_RUN_LATER: the lost first creation makes its pod after the second one was read as gone.
      if [[ "$3" == "${FAKE_RUN_LATER:-}" && ! -e "$S/made-$3" && "$(cat "$S/runs-$3" 2>/dev/null)" == 2 && ! -e "$S/later-done" ]]; then
        touch "$S/made-$3" "$S/later-done"
        exit 0
      fi
      [[ -e "$S/made-$3" || "$3" == "${FAKE_LEFTOVER:-}" || ("$3" == "${FAKE_STAYS:-}" && -e "$S/pod-cmd-$3") ]] && echo "pod/$3"
      exit 0
    fi
    if [[ "$*" == *"-o json"* && "$*" != *"-o jsonpath"* ]]; then
      if is_no_room "$3"; then no_room_json
      elif [[ "$3" == "${FAKE_RUNNING:-}" ]]; then echo '{"status":{"phase":"Running"}}'
      elif [[ "$3" == "${FAKE_EVICTED:-}" ]]; then echo '{"status":{"phase":"Failed","reason":"Evicted","message":"low on memory"}}'
      else echo '{"status":{"phase":"Succeeded"}}'; fi
      exit 0
    fi
    echo -n Completed ;;
  run\ *)
    if [[ -e "$S/made-$2" ]]; then echo "Error from server (AlreadyExists): pods \"$2\" already exists" >&2; exit 1; fi
    overrides="$(sed -n 's/^--overrides=//p' < <(printf '%s\n' "$@"))"
    runs=$(($(cat "$S/runs-$2" 2>/dev/null || echo 0) + 1))
    echo "$runs" >"$S/runs-$2"
    # FAKE_RUN_REFUSED: the first creation makes no pod. FAKE_RUN_LOST: it makes the pod, which
    # answers with FAKE_LOST_OPEN also open, but the client gets an error.
    if [[ ("$2" == "${FAKE_RUN_REFUSED:-}" || "$2" == "${FAKE_RUN_LATER:-}") && $runs == 1 ]]; then echo "Unable to connect to the server: EOF" >&2; exit 1; fi
    [[ "$2" == "${FAKE_RUN_LATE:-}" && $runs == 1 ]] && echo "$2" >"$S/late" || touch "$S/made-$2"
    jq -r '.spec.containers[0].command[2]' <<<"$overrides" >"$S/pod-cmd-$2"
    if [[ ("$2" == "${FAKE_RUN_LOST:-}" || "$2" == "${FAKE_RUN_LATE:-}") && $runs == 1 ]]; then echo "Unable to connect to the server: EOF" >&2; exit 1; fi ;;
  debug\ *)
    pod="$2" name=""
    while [[ $# -gt 0 && "$1" != -- ]]; do [[ "$1" == -c ]] && name="$2"; shift; done
    printf '%s\n' "$4" >"$S/cmd-$name"
    echo "${pod%-0}" >"$S/who-$name" ;;
  logs\ *)
    if [[ ("$2" == "${FAKE_RUN_LOST:-}" || "$2" == "${FAKE_RUN_LATE:-}") && "$(cat "$S/runs-$2")" == 1 ]]; then
      [[ -e "$S/made-$2" ]] || { echo "Error from server (NotFound): pods \"$2\" not found" >&2; exit 1; }
      { cat "$S/open"; echo "${FAKE_LOST_OPEN:-}"; } >"$S/open-lost"
      WHO=unknown OPEN="$S/open-lost" bash -c 'nc() { grep -qxF "$WHO $4:$5" "$OPEN"; }; '"$(cat "$S/pod-cmd-$2")"
    elif [[ -e "$S/pod-cmd-$2" ]]; then
      answer unknown "$(cat "$S/pod-cmd-$2")"
    else
      name="$4"
      answer "$(cat "$S/who-$name")" "$(cat "$S/cmd-$name")"
    fi ;;
  *) echo "fake kubectl: unexpected $*" >&2; exit 9 ;;
esac
EOF
chmod +x "$TMP/bin/"*

# The open paths of the policy; every other path of the probe is closed.
OPEN_PATHS='ruum-server pg-rw.data.svc.cluster.local:5432
ruum-server spicedb.authz.svc.cluster.local:8443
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
  OUT="$(env PATH="$TMP/bin:$PATH" FAKE_STATE="$S" NETPOL_PROBE_PAUSE=0 NETPOL_PROBE_ROOM_WAIT=30 NETPOL_PROBE_ROOM_PAUSE=15 KUBE_READ_PAUSE=0 KUBE_POLL=0 ${envs[@]+"${envs[@]}"} bash "$PROBE" 2>&1)" || RC=$?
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
probe wrong -- 'unknown mailpit.ops.svc.cluster.local:8025'
code 1 "a wrong answer exits 1"
has "FAIL unknown-pod -> mailpit.ops.svc.cluster.local:8025: got 'open' (try 1), want closed" "names the wrong path"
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

echo "== netpol-probe.sh: no room on a node (card OPS-13)"
probe noroom_recovers FAKE_NO_ROOM_POD=probe FAKE_NO_ROOM_REASON=Unschedulable FAKE_NO_ROOM_N=2
code 0 "an Unschedulable probe pod waits, is made again, and passes when room opens"
has "WAIT netpol-probe/probe: waiting for room on any node (Unschedulable: 0/3 nodes are available: 3 Insufficient cpu.)" "prints a WAIT line saying what it waits for"
[[ "$(count '^WAIT ')" == 2 ]] && ok "netpol-probe: two WAIT lines for two Unschedulable tries" || bad "netpol-probe: $(count '^WAIT ') WAIT lines, want 2"
[[ "$(cat "$S/runs-probe" 2>/dev/null)" == 3 ]] && ok "netpol-probe: probe pod was made 3 times" || bad "netpol-probe: probe pod was made $(cat "$S/runs-probe" 2>/dev/null) times, want 3"
[[ "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: all 23 paths pass once room opens" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 23"
hasnt "RETRY" "no tunnel RETRY line during a room wait"
hasnt "FAIL" "no FAIL line when room opens in time"

probe noroom_end FAKE_NO_ROOM_POD=probe FAKE_NO_ROOM_REASON=Unschedulable
code 3 "no room to the end exits 3 (a check could not run, not a wrong answer)"
has "WAIT netpol-probe/probe: waiting for room on any node (Unschedulable:" "waits before giving up"
[[ "$(cat "$S/runs-probe" 2>/dev/null)" == 3 ]] && ok "netpol-probe: bounded retries when room never opens" || bad "netpol-probe: probe pod ran $(cat "$S/runs-probe" 2>/dev/null) times, want 3"
[[ "$(count '^FAIL unknown-pod -> .*: not checked: no room on any node (Unschedulable:')" == 9 ]] &&
  ok "netpol-probe: every unchecked path is FAIL with 'not checked: no room on ...'" || bad "netpol-probe: $(count '^FAIL unknown-pod -> ') no-room FAIL lines, want 9"
hasnt "PASS unknown-pod" "no PASS line for an unchecked pod"
hasnt "SKIP unknown-pod" "no SKIP line for an unchecked pod"
hasnt "INFRA" "no room is FAILED (not checked), not INFRA"
has "netpol probe: FAILED (a check could not run)" "the last line says a check could not run"
hasnt "a path got a wrong answer" "the last line does not claim a wrong answer"
[[ "$(count '^PASS ')" == 14 ]] && ok "netpol-probe: the other paths still pass" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 14"

probe noroom_and_wrong FAKE_NO_ROOM_POD=probe FAKE_NO_ROOM_REASON=Unschedulable -- 'ruum-server zitadel.auth.svc.cluster.local:8080'
code 1 "a wrong answer next to a check that could not run exits 1"
has "FAIL ruum-server -> zitadel.auth.svc.cluster.local:8080: got 'open' (try 1), want closed" "keeps the wrong answer FAIL line"
has "FAIL unknown-pod -> pg-rw.data.svc.cluster.local:5432: not checked: no room on any node" "keeps the no-room FAIL line"
has "netpol probe: FAILED (a path got a wrong answer, and a check could not run)" "the last line names both"

echo "== netpol-probe.sh: probe pods that do not end well (card OPS-13)"
probe running FAKE_RUNNING=probe -- 'unknown mailpit.ops.svc.cluster.local:8025'
code 1 "what a pod answered before it hung still counts"
has "FAIL unknown-pod -> mailpit.ops.svc.cluster.local:8025: got 'open' (try 1), want closed" "its wrong answer is a FAIL line"
probe runlost FAKE_RUN_LOST=probe FAKE_LOST_OPEN='unknown mailpit.ops.svc.cluster.local:8025'
code 1 "a pod that was made although its creation gave an error still counts"
has "FAIL unknown-pod -> mailpit.ops.svc.cluster.local:8025: got 'open' (try 1), want closed" "its wrong answer is a FAIL line"
probe runlate FAKE_RUN_LATE=probe NETPOL_PROBE_PAUSE=7 FAKE_LOST_OPEN='unknown mailpit.ops.svc.cluster.local:8025'
code 1 "a pod that appears only after the read that did not find it still counts"
has "FAIL unknown-pod -> mailpit.ops.svc.cluster.local:8025: got 'open' (try 2), want closed" "its wrong answer is a FAIL line of the next try"
probe runlater FAKE_RUN_LATER=probe
code 3 "a pod that appears only after the next try has answered does not let the run pass"
has "FAIL the probe pod netpol-probe/probe: not checked: a creation that had failed made it after its probe" "and is named"
[[ "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: the paths themselves pass" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 23"
probe runlast FAKE_RUN_LATE=probe
code 3 "a pod that appears only after the last probe does not let the run pass"
has "FAIL the probe pod netpol-probe/probe: not checked: a creation that had failed made it after its probe" "and is named too"
probe rununread FAKE_RUN_LATE=probe FAKE_POD_UNREAD=probe KUBE_READ_TRIES=2
code 3 "nor does one whose creation and first reads both failed (Kimi, integration 52)"
has "FAIL the probe pod netpol-probe/probe: not checked: a creation that had failed made it after its probe" "and it is named"
[[ "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: the paths of its next try pass" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 23"
probe runrefused FAKE_RUN_REFUSED=probe
code 0 "a pod that was really not made is made again"
has "RETRY pod_probe probe -: 9 of 9 paths without an answer (try 1 of 3): the probe pod netpol-probe/probe was not made: Unable to connect to the server: EOF" "and the retry names the error"
probe evicted FAKE_EVICTED=probe FAKE_SILENT_WHO=unknown
code 2 "a pod that the node ended without an answer is an infrastructure error"
has "INFRA unknown-pod -> pg-rw.data.svc.cluster.local:5432: no answer after 3 tries (not a policy result): the probe pod netpol-probe/probe did not run to its end (phase Failed, Evicted: low on memory)" "and the line names the reason"
probe stays FAKE_STAYS=probe KUBE_READ_TRIES=2
code 0 "a finished pod that cannot be removed does not change the result"
has "WARNING the probe pod netpol-probe/probe could not be removed: the pod netpol-probe/probe is still there after its delete" "and is a warning that names it"
[[ "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: every path passes" || bad "netpol-probe: $(count '^PASS ') PASS lines, want 23"

echo "== netpol-probe.sh: pods of the release before (integration 52)"
for ns in ruum edge; do
  probe "ending_$ns" FAKE_ENDING=$ns FAKE_ENDING_UNTIL=60
  code 0 "a pod in $ns that ends within the wait does not change the result"
  has "WAIT pods of the release before still end: old-1" "the run says what it waits for ($ns)"
  [[ "$(cat "$S/clock")" == 60 ]] && ok "netpol-probe: no probe before the old pod of $ns is gone" || bad "netpol-probe: the wait ended at $(cat "$S/clock" 2>/dev/null) s, want 60"
  [[ "$(count '^WAIT ')" == 1 && "$(count '^PASS ')" == 23 ]] && ok "netpol-probe: one WAIT line, every path passes" || bad "netpol-probe: $(count '^WAIT ') WAIT lines and $(count '^PASS ') PASS lines, want 1 and 23"
done
probe ending_stays FAKE_ENDING=ruum FAKE_ENDING_UNTIL=99999
code 3 "a pod that still ends after the wait: a check could not run"
has "FAIL the pods of the release before: not checked: still ending after 180 s: old-1" "and is named"
probe pods_unread FAKE_PODS_UNREAD=edge KUBE_READ_TRIES=2
code 3 "pods that cannot be read: a check could not run, never a pass"
has "not checked: cannot read the pods of edge: Unable to connect to the server: EOF" "and the line names the error"

echo "== netpol-probe.sh: a read that fails is never a SKIP or a closed path (integration 52)"
probe gateway_unread FAKE_GATEWAY_UNREAD=1 KUBE_READ_TRIES=2
code 3 "the gateway pods cannot be read: a check could not run, never a pass"
has "FAIL the app runtime: not checked: cannot read the ruum-gateway pods: Unable to connect to the server: EOF" "the app runtime is not skipped"
has "FAIL the isolation of sandboxes and builds: not checked: cannot read the ruum-gateway pods: Unable to connect to the server: EOF" "nor is the isolation"
hasnt "SKIP the app runtime" "and no SKIP line says that the release has none"
# The function check alone: a target whose address is empty, or that is no address.
OUT="$(awk '/^TRY_MARK=/,/^NO_ROOM_MARK=/; /^(answers|check|no_room_reason|last_error)\(\) \{/,/^\}/' "$PROBE" >"$TMP/check.sh"
  bash -c '. "$1"; fail=0 unrun=0 infra=0
    for t in :8493 None:8493; do check sandbox "$t closed" "$t" closed; done
    check sandbox "10.0.0.7:8493 closed" 10.0.0.7:8493 closed; echo "fail=$fail unrun=$unrun"' _ "$TMP/check.sh" 2>&1)"
has "FAIL sandbox -> :8493: not checked: its address could not be read" "a target without an address is not a closed path"
has "FAIL sandbox -> None:8493: not checked: its address could not be read" "nor is a Service without an address"
has "PASS sandbox -> 10.0.0.7:8493 closed" "an address that was read is checked"
has "fail=0 unrun=1" "and the run says that a check could not run"

echo "== netpol-probe.sh: its namespace (card CISAFE)"
probe ns-stuck FAKE_NS_STUCK=1
code 3 "a namespace of the run before that does not go away is a check that could not run"
has "does not go away: error: timed out" "says why"
[[ ! -e "$S/answered" ]] && ok "netpol-probe: nothing is probed in a namespace that ends" || bad "netpol-probe: probes in a namespace that ends"
for v in create label; do
  probe "ns-$v" FAKE_NS_REFUSED=$v
  code 3 "a namespace that '$v' cannot set up is a check that could not run"
done

echo "== netpol-probe.sh: settings"
probe octal FAKE_NO_ROOM_POD=probe NETPOL_PROBE_ROOM_WAIT=0090 NETPOL_PROBE_ROOM_PAUSE=0080
code 3 "a setting with leading zeros is a decimal number"
has "trying again in 80s (at most 90s more in this run)" "the first pause is the full one"
has "trying again in 10s (at most 10s more in this run)" "the last pause ends with the waiting"
probe badtries NETPOL_PROBE_TRIES=0
code 64 "NETPOL_PROBE_TRIES=0 is refused (a usage error, exit 64)"
[[ ! -s "$S/calls" ]] && ok "netpol-probe: nothing runs with a bad setting" || bad "netpol-probe: kubectl ran with a bad setting"
probe badroomwait NETPOL_PROBE_ROOM_WAIT=x
code 64 "NETPOL_PROBE_ROOM_WAIT=x is refused (exit 64)"
[[ ! -s "$S/calls" ]] && ok "netpol-probe: nothing runs with bad NETPOL_PROBE_ROOM_WAIT" || bad "netpol-probe: kubectl ran with bad NETPOL_PROBE_ROOM_WAIT"
probe badroompause NETPOL_PROBE_ROOM_PAUSE=-1
code 64 "NETPOL_PROBE_ROOM_PAUSE=-1 is refused (exit 64)"
[[ ! -s "$S/calls" ]] && ok "netpol-probe: nothing runs with bad NETPOL_PROBE_ROOM_PAUSE" || bad "netpol-probe: kubectl ran with bad NETPOL_PROBE_ROOM_PAUSE"

echo "== status.sh --netpol: tells a wrong answer from a check that could not run (card OPS-13)"
W="$TMP/stg"
mkdir -p "$W/ops"
cp "$HERE/../status.sh" "$W/status.sh"
cat >"$W/lib.sh" <<'EOF'
STG_HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG_TUNNEL_KEY=/dev/null STG_TUNNEL_KNOWN_HOSTS=/dev/null
stg_tunnel_up() { :; }
stg_warn() { :; }
EOF
cat >"$W/tool.sh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "${FAKE_NETPOL_LINE:-netpol probe: all paths as expected}"
exit "${FAKE_NETPOL_RC:-0}"
EOF
chmod +x "$W/tool.sh"
st() {
  RC=0
  OUT="$(env FAKE_NETPOL_RC="$1" FAKE_NETPOL_LINE="$2" bash "$W/status.sh" --netpol 2>&1)" || RC=$?
}
st 0 "netpol probe: all paths as expected"
code 0 "status.sh --netpol exits 0 when the probe passes"
hasnt "status.sh --netpol:" "prints no failure message on exit 0"
st 1 "netpol probe: FAILED (a path got a wrong answer)"
code 1 "status.sh --netpol exits 1 on a wrong answer"
has "status.sh --netpol: FAILED (a path got a wrong answer, or the probe did not start)" "names a wrong answer on exit 1"
st 2 "netpol probe: INCOMPLETE (no wrong answer, but some paths had no answer: an infrastructure error; run it again)"
code 2 "status.sh --netpol exits 2 on an infrastructure error"
has "status.sh --netpol: INCOMPLETE (no wrong answer, an infrastructure error; run it again)" "names an infrastructure error on exit 2"
st 3 "netpol probe: FAILED (a check could not run)"
code 3 "status.sh --netpol exits 3 when a check could not run"
has "status.sh --netpol: FAILED (a check could not run; no path got a wrong answer)" "says a check could not run and no path got a wrong answer on exit 3"
st 64 "netpol probe: NETPOL_PROBE_TRIES must be 1-99"
code 64 "status.sh --netpol exits 64 on a bad setting"
has "status.sh --netpol: bad NETPOL_PROBE_* or KUBE_* setting (exit 64)" "names a bad setting on exit 64"

[[ $failed == 0 ]] && echo "netpol-probe: all passed"
exit "$failed"
