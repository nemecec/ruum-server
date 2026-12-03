#!/usr/bin/env bash
# Tests of ops/first-sandbox-check.sh (card SBX-1), offline: a fake kubectl, talosctl and curl
# play the pod, its logs, the node's CRI file, the launch ledger, the server log, the copy and
# the wake. Each failure of a check fails (no pass on silence), no log line of the app reaches
# the output, and the check changes nothing for a pod that is not the test app. Needs jq. Exit 1
# on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/first-sandbox-check.sh"
APPDIR="$HERE/../testapps/node22-secret"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

INST=0190f0f0-0000-7000-8000-00000000c0de
APP=0190f0f0-0000-7000-8000-000000000002
HEX=0190f0f000007000800000000000c0de
POD="ruum-i-$HEX-1"
NPOD="ruum-i-$HEX-2"
UID1=11111111-1111-4111-8111-111111111111
UIDC=22222222-2222-4222-8222-222222222222
UIDN=33333333-3333-4333-8333-333333333333
VALUE=ruum-sbx1-fixed-test-value-0001
# A value that must never reach the output (a log line the fake app printed unredacted).
LEAK=leaked-value-9q8w7e

# The app and the check agree on the fixed value and the log lines.
grep -qF "const TEST_VALUE = '$VALUE';" "$APPDIR/server.js" && grep -qF "TEST_VALUE=$VALUE" "$CHECK" &&
  ok "first-sandbox: the app and the check use the same fixed fake test value" || bad "first-sandbox: the test value of the app and the check differ"
for l in sbx1-app=node22-secret sbx1-secret-unset sbx1-secret-match= sbx1-secret-out= sbx1-secret-err= proc1-write=refused proc1-write=allowed /proc/1/fd/1 /healthz /proc1; do
  grep -qF -- "$l" "$APPDIR/server.js" || bad "first-sandbox: the app has no '$l'"
done
grep -qE '^runtime: node22$' "$APPDIR/app.yaml" && grep -qE '^start: node server.js$' "$APPDIR/app.yaml" &&
  ! grep -qE '^secrets:' "$APPDIR/app.yaml" && ok "first-sandbox: the app is node22 and lists no secret until card W-4" ||
  bad "first-sandbox: app.yaml"
jq -e '(.dependencies // {}) == {} and (.scripts // {}) == {}' "$APPDIR/package.json" >/dev/null &&
  jq -e '.packages | length == 1' "$APPDIR/package-lock.json" >/dev/null && ok "first-sandbox: the app has no dependency and no install script" ||
  bad "first-sandbox: the app has dependencies or scripts"
if command -v node >/dev/null; then
  node --check "$APPDIR/server.js" && ok "first-sandbox: server.js parses" || bad "first-sandbox: server.js does not parse"
fi
bash -n "$CHECK" && ok "first-sandbox: the check parses" || bad "first-sandbox: the check does not parse"

pod_json() { # NAME UID INSTANCE [deleting]
  jq -n --arg n "$1" --arg u "$2" --arg i "$3" --arg app "$APP" --arg d "${4:-}" '{
    metadata: ({name: $n, uid: $u, resourceVersion: "9", creationTimestamp: "2026-12-03T08:00:00Z",
      labels: {"ruum.managed": "ruum-runtime", "ruum.instance": $i, "ruum.app": $app, "ruum.env": "live"}}
      + (if $d == "" then {} else {deletionTimestamp: "2026-12-03T08:10:00Z"} end)),
    spec: {nodeName: "stg-2", containers: [{name: "app"}]},
    status: {phase: "Running", containerStatuses: [{name: "app", restartCount: 0}]}}'
}

# scenario NAME: a fresh fake world in $TMP/NAME (the good case), then the test edits its files.
scenario() {
  F="$TMP/$1"
  mkdir -p "$F/bin"
  jq -n --argjson p "$(pod_json "$POD" "$UID1" "$INST")" '{items: [$p]}' >"$F/pods.json"
  jq -n --argjson p "$(pod_json "$NPOD" "$UIDN" "$INST")" '{items: [$p]}' >"$F/pods-after.json"
  printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-match=yes' 'sbx1-secret-out=<hidden secret>' 'sbx1-secret-err=<hidden secret>' >"$F/pod.log"
  cp "$F/pod.log" "$F/new.log"
  { echo "2026-12-03T08:00:01.1Z stdout F sbx1-app=node22-secret"; echo "2026-12-03T08:00:01.2Z stdout F sbx1-secret-out=<hidden secret>"; echo "2026-12-03T08:00:01.3Z stderr F sbx1-secret-err=<hidden secret>"; } >"$F/cri.log"
  echo 1 >"$F/exec_rc"
  echo "sh: can't create /proc/1/fd/1: Permission denied" >"$F/exec_err"
  echo "proc1-write=refused code=EACCES" >"$F/probe_out"
  echo "$INST $UID1" >"$F/rows"
  echo 1 >"$F/wake_rows"
  printf '\033[2m2026-12-03T08:00:00Z\033[0m \033[32m INFO\033[0m ruum_server: listening\n' >"$F/server.log"
  printf '2026-12-03T08:20:01Z \033[33m WARN\033[0m \033[2mruum::runtime\033[0m: a supervisor request was refused \033[3mpod\033[0m\033[2m=\033[0m"%s" \033[3mreason\033[0m\033[2m=\033[0m"the seal names another pod"\n' "$POD" >"$F/on_copy.log"
  printf '2026-12-03T08:20:06Z \033[33m WARN\033[0m \033[2mruum::runtime\033[0m: a sandbox pod that its run'"'"'s seal does not name (a crash between its create and its seal, or a pod made again) is ended (backlog I620-8) \033[3minstance\033[0m\033[2m=\033[0m%s \033[3mrun\033[0m\033[2m=\033[0m1\n' "$INST" >>"$F/on_copy.log"
  echo gone >"$F/copy_mode"
  cat >"$F/bin/kubectl" <<FAKE
#!/usr/bin/env bash
F="$F"
echo "kubectl \$*" >>"\$F/calls"
args="\$*"
case "\$args" in
  "-n ruum-apps get pods -l "*" -o json")
    if [[ -e "\$F/woken" ]]; then cat "\$F/pods-after.json"; else cat "\$F/pods.json"; fi ;;
  "-n ruum-apps logs $POD -c app "*) cat "\$F/pod.log" ;;
  "-n ruum-apps logs $NPOD -c app "*) cat "\$F/new.log" ;;
  "get node stg-2 -o jsonpath="*) printf 10.20.1.12 ;;
  "-n ruum-apps exec $POD -c app -- sh -c echo x > /proc/1/fd/1") cat "\$F/exec_err" >&2; exit "\$(cat "\$F/exec_rc")" ;;
  "-n ruum-apps exec $POD -c app -- node -e "*) cat "\$F/probe_out" ;;
  "-n data get cluster pg -o jsonpath="*) printf pg-2 ;;
  "-n data exec pg-2 -c postgres -- psql -U postgres -d ruum -tAX -c "*)
    [[ -e "\$F/db_down" ]] && exit 1
    sql="\${args#*-c }"
    if [[ "\$sql" =~ pod_uid\ =\ \'([0-9a-f-]+)\' ]]; then
      grep -c " \${BASH_REMATCH[1]}\$" "\$F/rows"
    elif [[ "\$sql" =~ instance_id\ in\ \((.*)\) ]]; then
      ids="\$(tr -d "'" <<<"\${BASH_REMATCH[1]}" | tr ',' ' ')"
      n=0; while read -r i _; do for w in \$ids; do [[ "\$i" == "\$w" ]] && n=\$((n + 1)); done; done <"\$F/rows"; echo "\$n"
    else exit 1; fi ;;
  "-n ruum get pods -l app=ruum-server -o jsonpath="*) printf 'ruum-server-a ruum-server-b' ;;
  "-n ruum logs ruum-server-a -c server "*) cat "\$F/server.log" ;;
  "-n ruum logs ruum-server-b -c server "*) : ;;
  "-n ruum-apps get pod $POD -o json") jq '.items[0]' "\$F/pods.json" ;;
  "-n ruum-apps delete pod $POD --wait=false") echo deleted >>"\$F/deletes" ;;
  "-n ruum-apps create -f "*)
    [[ -e "\$F/create_refused" ]] && { echo 'Error from server (Forbidden): admission denied' >&2; exit 1; }
    f="\${args#*-f }"; f="\${f%% *}"
    jq -e '.metadata.uid == null and .status == null and .metadata.resourceVersion == null and .metadata.name == "$POD"' "\$f" >/dev/null || exit 1
    echo "$UIDC" >"\$F/copy"; cat "\$F/on_copy.log" >>"\$F/server.log"; printf '%s' "$UIDC" ;;
  "-n ruum-apps get pod $POD -o jsonpath={.metadata.uid} --ignore-not-found")
    if [[ -e "\$F/copy" ]]; then
      polls=\$(( \$(cat "\$F/polls" 2>/dev/null || echo 0) + 1 )); echo "\$polls" >"\$F/polls"
      if [[ "\$(cat "\$F/copy_mode")" == stays || \$polls -lt 2 ]]; then cat "\$F/copy"; fi
    fi ;;
  *) echo "fake kubectl: unexpected \$args" >>"\$F/unexpected"; exit 1 ;;
esac
FAKE
  cat >"$F/bin/talosctl" <<FAKE
#!/usr/bin/env bash
echo "talosctl \$*" >>"$F/calls"
[[ "\$*" == "-n 10.20.1.12 read /var/log/pods/ruum-apps_${POD}_${UID1}/app/0.log" ]] || { echo "rpc error: not found" >&2; exit 1; }
cat "$F/cri.log"
FAKE
  cat >"$F/bin/curl" <<FAKE
#!/usr/bin/env bash
echo "curl \$*" >>"$F/calls"
if [[ ! -e "$F/woken" ]]; then
  touch "$F/woken"
  for _ in \$(seq 1 "\$(cat "$F/wake_rows")"); do echo "$INST $UIDN" >>"$F/rows"; done
fi
FAKE
  chmod +x "$F/bin/"*
}

# run [ARGS...]: the check against the fake world $F; sets out and rc.
run() {
  rc=0
  out="$(PATH="$F/bin:$PATH" RUUM_SBX_POLL=0 RUUM_SBX_COPY_WAIT=3 RUUM_SBX_WAKE_WAIT=3 TALOSCONFIG=/dev/null bash "$CHECK" "$@" 2>&1)" || rc=$?
}
has() { [[ "$out" == *"$1"* ]] && ok "first-sandbox: $2" || bad "first-sandbox: $2 (rc $rc): $out"; }
lacks() { [[ "$out" != *"$1"* ]] || bad "first-sandbox: $2: '$1' in the output: $out"; }
code() { [[ $rc == "$1" ]] && ok "first-sandbox: $2 (exit $1)" || bad "first-sandbox: $2: exit $rc, want $1: $out"; }
noleak() { lacks "$LEAK" "no app log line in the output"; lacks "$VALUE" "the test value is not printed here"; }

# The good case.
scenario good
run --instance "$INST" --host smoke.t.apps.staging.ruumapps.net
code 0 "every check passes on a good sandbox"
has "PASS kubectl logs of the pod show '<hidden secret>'" "the redaction in kubectl logs"
has "PASS the app's secret holds the fixed fake test value" "the app confirms the fixed value"
has "PASS the node's CRI log of the pod (3 lines on stg-2) holds no copy" "the CRI file through talosctl"
has "PASS exec of 'echo x > /proc/1/fd/1' in the app container fails with Permission denied" "the exec write to PID 1"
has "PASS the app's endpoint /proc1 reports its write to /proc/1/fd/1 refused (EACCES)" "the app's own /proc1 endpoint"
has "PASS runtime_launches holds exactly one launch of the pod (1 for the instance)" "one launch row"
has "PASS the server log has no refused supervisor request" "no refused line before the copy"
has "PASS the hand-made copy got no launch (no row for its uid; 1 'a supervisor request was refused' lines)" "the copy is refused (colour codes removed)"
has "PASS the server ended the run as killed and deleted the copy" "I620-8 ends the copy"
has "PASS the new pod got exactly one launch, and runtime_launches of the app's instances grew by one (1 to 2)" "one more launch after the wake"
has "PASS the new pod's log holds no copy of the test value" "the new pod's log"
noleak
[[ ! -e "$F/unexpected" ]] && ok "first-sandbox: only the expected kubectl calls" || bad "first-sandbox: unexpected calls: $(cat "$F/unexpected")"
[[ "$(grep -c "delete pod" "$F/calls")" == 1 ]] && ok "first-sandbox: the check deletes only the original pod when the server ends the copy" || bad "first-sandbox: delete calls: $(grep 'delete' "$F/calls")"
grep -q "kubectl -n data exec pg-2 -c postgres -- psql -U postgres -d ruum -tAX -c select count(\*) from runtime_launches where pod_uid = '$UID1'" "$F/calls" &&
  ok "first-sandbox: the ledger query names the pod's uid" || bad "first-sandbox: the ledger query"

scenario byapp
run --app "$APP" --no-copy
code 0 "--app finds the live pod; --no-copy stops after the read-only checks"
has "NOTE --no-copy" "--no-copy says what it skipped"
! grep -q "delete\|create\|curl" "$F/calls" && ok "first-sandbox: --no-copy deletes, creates and requests nothing" || bad "first-sandbox: --no-copy changed something"
grep -qF -- "-l ruum.managed=ruum-runtime,ruum.app=$APP,ruum.env=live" "$F/calls" && ok "first-sandbox: --app selects the app's live pods" || bad "first-sandbox: --app selector"

# The value in the pod's log: FAIL, nothing printed, no copy.
scenario leak
printf '%s\n' 'sbx1-app=node22-secret' "sbx1-secret-out=$VALUE" "sbx1-secret-err=$LEAK" >"$F/pod.log"
run --instance "$INST" --host h.example
code 1 "the test value in kubectl logs fails"
has "FAIL the log of $POD holds the test value (1 lines)" "the count of leaked lines"
noleak
! grep -q "delete pod" "$F/calls" && ok "first-sandbox: no copy after a failure" || bad "first-sandbox: copied after a failure"

scenario nohidden
printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-match=yes' 'sbx1-secret-out=<hidden secret>' "sbx1-secret-err=$LEAK" >"$F/pod.log"
run --instance "$INST" --no-copy
code 1 "a secret line without the marker fails (another value, or a cut line)"
noleak

scenario othervalue
sed -i.b 's/match=yes/match=no/' "$F/pod.log"
run --instance "$INST" --no-copy
code 1 "a secret that is not the fixed test value fails"
has "set SBX1_TEST_SECRET to ruum-sbx1-fixed-test-value-0001" "the hint names the fixed value"

# The CRI file.
scenario crileak
echo "2026-12-03T08:00:02Z stdout F x=$VALUE" >>"$F/cri.log"
run --instance "$INST" --no-copy
code 1 "the test value in the node's CRI file fails"
has "FAIL the node's CRI log of the pod holds the test value (1 lines)" "the CRI count"
scenario criwrong
grep -v sbx1-app "$F/cri.log" >"$F/c" && mv "$F/c" "$F/cri.log"
run --instance "$INST" --no-copy
code 1 "a CRI file without the app's first line fails (wrong or rotated file)"
scenario criempty
: >"$F/cri.log"
run --instance "$INST" --no-copy
code 1 "an empty CRI file fails"
scenario crinone
sed -i.b 's/10.20.1.12/10.20.1.99/' "$F/bin/kubectl"
run --instance "$INST" --no-copy
code 1 "an unreadable CRI file fails"
has "talosctl read of the pod's CRI log on stg-2 failed: rpc error: not found" "the talosctl error is shown"

# PID 1's standard output.
scenario execok
echo 0 >"$F/exec_rc"; : >"$F/exec_err"
run --instance "$INST" --no-copy
code 1 "a write to /proc/1/fd/1 that succeeds fails"
scenario execother
echo "sh: not found" >"$F/exec_err"
run --instance "$INST" --no-copy
code 1 "an exec that fails for another reason fails (no pass on silence)"
has "failed without 'Permission denied' (exit 1): sh: not found" "the exec error is shown"
scenario probeok
echo "proc1-write=allowed" >"$F/probe_out"
run --instance "$INST" --no-copy
code 1 "the app's endpoint reporting a write that went through fails"
scenario probenone
: >"$F/probe_out"
run --instance "$INST" --no-copy
code 1 "no answer of the app's endpoint fails"

# The ledger and the server log.
scenario tworows
echo "$INST $UID1" >>"$F/rows"
run --instance "$INST" --no-copy
code 1 "two launch rows for the pod fail"
scenario norow
: >"$F/rows"
run --instance "$INST" --no-copy
code 1 "no launch row for the pod fails"
scenario dbdown
touch "$F/db_down"
run --instance "$INST" --no-copy
code 1 "an unreadable ledger fails"
has "runtime_launches could not be read" "the ledger error"
scenario refused
cat "$F/on_copy.log" >>"$F/server.log"
run --instance "$INST" --no-copy
code 1 "a refused supervisor request for the pod fails"
scenario second
echo "WARN ruum::runtime: a second launch of a pod was refused pod=$POD" >>"$F/server.log"
run --instance "$INST" --no-copy
code 1 "a second launch for the pod fails"

# The secret is not set (card W-4): BLOCKED, the other checks still run.
scenario unset
printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-unset' >"$F/pod.log"
grep -v hidden "$F/cri.log" >"$F/c" && mv "$F/c" "$F/cri.log"
run --instance "$INST" --host h.example
code 3 "an app without its secret is BLOCKED, not passed"
has "BLOCKED the app has no SBX1_TEST_SECRET: app secrets need card W-4" "the blocked line names W-4"
has "PASS the server ended the run as killed and deleted the copy" "the other checks still run without the secret"

# Not the test app: stop before any change.
scenario other
printf '%s\n' 'ruum-node22-smoke' >"$F/pod.log"
run --instance "$INST" --host h.example
code 1 "another app's pod fails"
has "not the first-sandbox app" "it says why"
! grep -q "delete\|create\|exec\|curl" "$F/calls" && ok "first-sandbox: nothing is changed or run in another app's pod" || bad "first-sandbox: touched another app's pod"

# The copy.
scenario stays
echo stays >"$F/copy_mode"
run --instance "$INST" --host h.example
code 1 "a copy that the server does not end fails"
has "FAIL the hand-made copy was still there after 3s" "the copy that stays"
[[ "$(grep -c "delete pod $POD" "$F/calls")" == 2 ]] && ok "first-sandbox: the check deletes a copy the server left" || bad "first-sandbox: the copy was not deleted: $(grep delete "$F/calls")"
scenario race
grep -v I620-8 "$F/on_copy.log" >"$F/c" && mv "$F/c" "$F/on_copy.log"
run --instance "$INST" --host h.example
code 3 "a copy that went without the I620-8 line is BLOCKED (the check's race), not passed"
scenario copyrow
sed -i.b "s|echo \"$UIDC\" >\"\$F/copy\";|echo \"$UIDC\" >\"\$F/copy\"; echo \"$INST $UIDC\" >>\"\$F/rows\";|" "$F/bin/kubectl"
run --instance "$INST" --host h.example
code 1 "a launch row for the copy fails"
has "FAIL the hand-made copy has 1 rows in runtime_launches" "the copy's row"
scenario refusedcreate
touch "$F/create_refused"
run --instance "$INST" --host h.example
code 3 "a copy refused at its create is BLOCKED with the reason"
has "admission denied" "the refusal is shown"

# The wake.
scenario nohost
run --instance "$INST"
code 3 "without --host the launch count after a wake is BLOCKED"
scenario tworowswake
echo 2 >"$F/wake_rows"
run --instance "$INST" --host h.example
code 1 "two launch rows for the new pod fail"
scenario nowake
cp "$F/pods.json" "$F/pods-after.json"
jq '.items[0].metadata.deletionTimestamp = "x"' "$F/pods.json" >"$F/p" && mv "$F/p" "$F/pods-after.json"
run --instance "$INST" --host h.example
code 1 "no new pod after the wake fails"
scenario newleak
echo "sbx1-secret-out=$VALUE" >>"$F/new.log"
run --instance "$INST" --host h.example
code 1 "the test value in the new pod's log fails"

# Arguments and tools.
scenario args
for a in "" "--instance" "--instance x" "--instance $INST --app $APP" "--instance $INST --host bad/host" "--bogus"; do
  # shellcheck disable=SC2086
  run $a
  [[ $rc == 2 ]] || bad "first-sandbox: arguments '$a' gave exit $rc, want 2"
done
ok "first-sandbox: bad arguments exit 2"
scenario nopod
echo '{"items": []}' >"$F/pods.json"
run --instance "$INST"
code 1 "no Running pod fails"
scenario manypods
jq --argjson p "$(pod_json "$NPOD" "$UIDN" "$INST")" '.items += [$p]' "$F/pods.json" >"$F/p" && mv "$F/p" "$F/pods.json"
run --instance "$INST"
code 1 "two Running pods fail"
has "more than one Running pod" "it says why"

[[ $failed == 0 ]] && echo "first-sandbox tests: all passed" || echo "first-sandbox tests: FAILED"
exit "$failed"
