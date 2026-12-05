#!/usr/bin/env bash
# Tests of ops/first-sandbox-check.sh (card SBX-1), offline: a fake kubectl, talosctl and curl
# play the pod, its logs, the node's CRI file, the launch ledger, the server log, the scale to
# zero and the wake, and the copy. Each failure of a check fails (no pass on silence), no app
# output reaches the check's output, and the check changes nothing in a pod that is not the
# given app's or does not start like the test app. Needs jq. Exit 1 on any failure; prints
# ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/first-sandbox-check.sh"
APPDIR="$HERE/../testapps/node22-secret"
TMP="$(mktemp -d)"
trap '[[ -n "${KEEP:-}" ]] || rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

INST=0190f0f0-0000-7000-8000-00000000c0de
APP=0190f0f0-0000-7000-8000-000000000002
OTHER_APP=0190f0f0-0000-7000-8000-000000000099
HEX=0190f0f000007000800000000000c0de
POD="ruum-i-$HEX-1"
NPOD="ruum-i-$HEX-2"
UID1=11111111-1111-4111-8111-111111111111
UIDC=22222222-2222-4222-8222-222222222222
UIDN=33333333-3333-4333-8333-333333333333
VALUE=ruum-sbx1-fixed-test-value-0001
# A value that must never reach the output (app output the fake app printed unredacted).
LEAK=leaked-value-9q8w7e

# The app and the check agree on the fixed value and the log lines.
grep -qF "const TEST_VALUE = '$VALUE';" "$APPDIR/server.js" && grep -qF "TEST_VALUE=$VALUE" "$CHECK" &&
  ok "first-sandbox: the app and the check use the same fixed fake test value" || bad "first-sandbox: the test value of the app and the check differ"
for l in sbx1-app=node22-secret sbx1-secret-unset sbx1-secret-match= sbx1-secret-out= sbx1-secret-err= proc1-write=refused proc1-write=allowed /proc/1/fd/1 /healthz /proc1; do
  grep -qF -- "$l" "$APPDIR/server.js" || bad "first-sandbox: the app has no '$l'"
done
grep -n "console.log" "$APPDIR/server.js" | head -n 1 | grep -qF "sbx1-app=node22-secret" &&
  ok "first-sandbox: the app's first line is its marker" || bad "first-sandbox: the app's first output is not its marker"
# Card W-4: the app lists its one entered secret (and nothing else in secrets).
grep -qE '^runtime: node22$' "$APPDIR/app.yaml" && grep -qE '^start: node server.js$' "$APPDIR/app.yaml" &&
  grep -qxF 'secrets: [SBX1_TEST_SECRET]' "$APPDIR/app.yaml" && [[ "$(grep -c 'SBX1_TEST_SECRET' "$APPDIR/app.yaml")" -ge 1 ]] &&
  [[ "$(grep -cE '^secrets:' "$APPDIR/app.yaml")" == 1 ]] && grep -qF 'process.env.SBX1_TEST_SECRET' "$APPDIR/server.js" &&
  ok "first-sandbox: the app is node22 and lists the entered secret SBX1_TEST_SECRET (card W-4)" ||
  bad "first-sandbox: app.yaml"
jq -e '(.dependencies // {}) == {} and (.scripts // {}) == {}' "$APPDIR/package.json" >/dev/null &&
  jq -e '.packages | length == 1' "$APPDIR/package-lock.json" >/dev/null && ok "first-sandbox: the app has no dependency and no install script" ||
  bad "first-sandbox: the app has dependencies or scripts"
if command -v node >/dev/null; then
  node --check "$APPDIR/server.js" && ok "first-sandbox: server.js parses" || bad "first-sandbox: server.js does not parse"
fi
bash -n "$CHECK" && ok "first-sandbox: the check parses" || bad "first-sandbox: the check does not parse"

pod_json() { # NAME UID INSTANCE [APP]
  jq -n --arg n "$1" --arg u "$2" --arg i "$3" --arg app "${4:-$APP}" '{
    metadata: {name: $n, uid: $u, resourceVersion: "9", creationTimestamp: "2026-12-03T08:00:00Z",
      labels: {"ruum.managed": "ruum-runtime", "ruum.instance": $i, "ruum.app": $app, "ruum.env": "live"}},
    spec: {nodeName: "stg-2", containers: [{name: "app"}]},
    status: {phase: "Running", containerStatuses: [{name: "app", restartCount: 0}]}}'
}

# scenario NAME: a fresh fake world in $TMP/NAME (the good case), then the test edits its files.
# Stages: "running" (pods.json), "idle" (no pod: the first count of the app's pods scales it to
# zero, unless the file noidle exists), "woken" (pods-after.json, after the first curl).
scenario() {
  F="$TMP/$1"
  mkdir -p "$F/bin"
  jq -n --argjson p "$(pod_json "$POD" "$UID1" "$INST")" '{items: [$p]}' >"$F/pods.json"
  jq -n --argjson p "$(pod_json "$NPOD" "$UIDN" "$INST")" '{items: [$p]}' >"$F/pods-after.json"
  echo running >"$F/stage"
  printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-match=yes' 'sbx1-secret-out=<hidden secret>' 'sbx1-secret-err=<hidden secret>' >"$F/pod.log"
  cp "$F/pod.log" "$F/new.log"
  { echo "2026-12-03T08:00:01.1Z stdout F sbx1-app=node22-secret"; echo "2026-12-03T08:00:01.2Z stdout F sbx1-secret-out=<hidden secret>"; echo "2026-12-03T08:00:01.3Z stderr F sbx1-secret-err=<hidden secret>"; } >"$F/cri.log"
  echo 1 >"$F/exec_rc"
  echo "sh: can't create /proc/1/fd/1: Permission denied" >"$F/exec_err"
  echo "proc1-write=refused code=EACCES" >"$F/probe_out"
  echo "$INST $UID1" >"$F/rows"
  echo 1 >"$F/wake_rows"
  echo 0 >"$F/server_restarts"
  : >"$F/server-prev.log"
  printf '\033[2m2026-12-03T08:00:00Z\033[0m \033[32m INFO\033[0m ruum_server: listening\n' >"$F/server.log"
  # Written to the server log when the copy is made; @POD@ is the copy's name.
  printf '2026-12-03T08:20:01Z \033[33m WARN\033[0m \033[2mruum::runtime\033[0m: a supervisor request was refused \033[3mpod\033[0m\033[2m=\033[0m"@POD@" \033[3mreason\033[0m\033[2m=\033[0m"the seal names another pod"\n' >"$F/on_copy.log"
  printf '2026-12-03T08:20:06Z \033[33m WARN\033[0m \033[2mruum::runtime\033[0m: a sandbox pod that its run'"'"'s seal does not name (a crash between its create and its seal, or a pod made again) is ended (backlog I620-8) \033[3minstance\033[0m\033[2m=\033[0m%s \033[3mrun\033[0m\033[2m=\033[0m1\n' "$INST" >>"$F/on_copy.log"
  echo gone >"$F/copy_mode"
  cat >"$F/bin/kubectl" <<FAKE
#!/usr/bin/env bash
F="$F"
echo "kubectl \$*" >>"\$F/calls"
args="\$*"
stage="\$(cat "\$F/stage")"
pods() { case "\$stage" in running) cat "\$F/pods.json" ;; idle) echo '{"items": []}' ;; woken) cat "\$F/pods-after.json" ;; esac; }
# The current pod of a name: the copy when there is one, else the listed pod.
pod_named() {
  if [[ -e "\$F/copy" && "\$(cut -d' ' -f1 "\$F/copy")" == "\$1" ]]; then
    jq --arg u "\$(cut -d' ' -f2 "\$F/copy")" '.metadata.uid = \$u | del(.status)' "\$F/copy.json"
  else pods | jq -e --arg n "\$1" '.items[] | select(.metadata.name == \$n)'; fi
}
case "\$args" in
  "-n ruum-apps get pods -l ruum.managed=ruum-runtime,ruum.app="*",ruum.env=live -o json") pods ;;
  "-n ruum-apps get pods -l ruum.managed=ruum-runtime,ruum.app="*",ruum.env=live -o name")
    if [[ "\$stage" == running && ! -e "\$F/noidle" ]]; then echo idle >"\$F/stage"; exit 0; fi
    pods | jq -r '.items[] | "pod/" + .metadata.name' ;;
  "logs -n ruum-apps $POD -c app "*) cat "\$F/pod.log" ;;
  "logs -n ruum-apps $NPOD -c app "*) cat "\$F/new.log" ;;
  "get node stg-2 -o jsonpath="*) printf 10.20.1.12 ;;
  "-n ruum-apps exec "*" -c app -- sh -c echo x > /proc/1/fd/1") cat "\$F/exec_err" >&2; exit "\$(cat "\$F/exec_rc")" ;;
  "-n ruum-apps exec "*" -c app -- node -e "*) cat "\$F/probe_out"; echo "$LEAK" >&2 ;;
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
  "-n ruum get pods -l app=ruum-server -o json")
    jq -n --argjson r "\$(cat "\$F/server_restarts")" '{items: [
      {metadata: {name: "ruum-server-a"}, status: {containerStatuses: [{name: "server", restartCount: \$r}]}},
      {metadata: {name: "ruum-server-b"}, status: {containerStatuses: [{name: "server", restartCount: 0}]}}]}' ;;
  "logs -n ruum ruum-server-a -c server --previous "*) cat "\$F/server-prev.log" ;;
  "logs -n ruum ruum-server-a -c server "*)
    # Card OPS-3: a line that reaches the log only after some reads since the copy (late.log).
    if [[ -e "\$F/late.log" && -e "\$F/copied" ]]; then
      reads=\$(( \$(cat "\$F/late_reads" 2>/dev/null || echo 0) + 1 )); echo "\$reads" >"\$F/late_reads"
      [[ \$reads -lt 4 ]] || { cat "\$F/late.log" >>"\$F/server.log"; rm "\$F/late.log"; }
    fi
    cat "\$F/server.log" ;;
  "logs -n ruum ruum-server-b -c server "*) [[ -e "\$F/copied" && -e "\$F/server_err_after_copy" ]] && exit 1; : ;;
  "-n ruum-apps get pod "*" -o json") pod_named "\$5" ;;
  "delete --raw /api/v1/namespaces/ruum-apps/pods/"*" -f "*)
    name="\${args#delete --raw /api/v1/namespaces/ruum-apps/pods/}"; name="\${name%% *}"; f="\${args##* -f }"
    want="\$(jq -r .preconditions.uid "\$f")"
    have="\$(pod_named "\$name" | jq -r .metadata.uid)"
    [[ "\$want" == "\$have" ]] || { echo "Precondition failed: UID in precondition: \$want, UID in object meta: \$have" >&2; exit 1; }
    echo "\$name \$want" >>"\$F/deletes"
    [[ -e "\$F/copy" && "\$(cut -d' ' -f2 "\$F/copy")" == "\$want" ]] && rm "\$F/copy"; exit 0 ;;
  "-n ruum-apps create -f "*)
    [[ -e "\$F/create_refused" ]] && { echo 'Error from server (Forbidden): admission denied' >&2; exit 1; }
    f="\${args#*-f }"; f="\${f%% *}"
    jq -e '.metadata.uid == null and .status == null and .metadata.resourceVersion == null' "\$f" >/dev/null || exit 1
    name="\$(jq -r .metadata.name "\$f")"; cp "\$f" "\$F/copy.json"; touch "\$F/copied"
    echo "\$name $UIDC" >"\$F/copy"; sed "s/@POD@/\$name/" "\$F/on_copy.log" >>"\$F/server.log"
    [[ -e "\$F/copy_row" ]] && echo "$INST $UIDC" >>"\$F/rows"
    [[ -e "\$F/create_lost" ]] && { echo 'unexpected EOF' >&2; exit 1; }
    printf '%s' "$UIDC" ;;
  "-n ruum-apps get pod "*" -o jsonpath={.metadata.uid} --ignore-not-found")
    if [[ -e "\$F/copy" ]]; then
      polls=\$(( \$(cat "\$F/polls" 2>/dev/null || echo 0) + 1 )); echo "\$polls" >"\$F/polls"
      if [[ "\$(cat "\$F/copy_mode")" == stays || \$polls -lt 2 ]]; then cut -d' ' -f2 "\$F/copy"; else rm "\$F/copy"; fi
    fi ;;
  *) echo "fake kubectl: unexpected \$args" >>"\$F/unexpected"; exit 1 ;;
esac
FAKE
  cat >"$F/bin/talosctl" <<FAKE
#!/usr/bin/env bash
echo "talosctl \$*" >>"$F/calls"
case "\$*" in
  "-n 10.20.1.12 read /var/log/pods/ruum-apps_${POD}_${UID1}/app/0.log") cat "$F/cri.log" ;;
  *) echo "rpc error: not found" >&2; exit 1 ;;
esac
FAKE
  cat >"$F/bin/curl" <<FAKE
#!/usr/bin/env bash
echo "curl \$*" >>"$F/calls"
if [[ "\$(cat "$F/stage")" == idle ]]; then
  echo woken >"$F/stage"
  for _ in \$(seq 1 "\$(cat "$F/wake_rows")"); do echo "$INST $UIDN" >>"$F/rows"; done
fi
FAKE
  chmod +x "$F/bin/"*
}

# run [ARGS...]: the check against the fake world $F; sets out and rc.
run() {
  rc=0
  out="$(PATH="$F/bin:$PATH" RUUM_SBX_POLL=0 RUUM_SBX_COPY_WAIT=3 RUUM_SBX_WAKE_WAIT=3 RUUM_SBX_IDLE_WAIT=3 RUUM_SBX_LINE_WAIT="${LINE_WAIT_OVERRIDE:-3}" \
    RUUM_SBX_LOG_LIMIT="${LIMIT_OVERRIDE:-52428800}" TALOSCONFIG=/dev/null bash "$CHECK" "$@" 2>&1)" || rc=$?
}
has() { [[ "$out" == *"$1"* ]] && ok "first-sandbox: $2" || bad "first-sandbox: $2 (rc $rc): $out"; }
lacks() { [[ "$out" != *"$1"* ]] || bad "first-sandbox: $2: '$1' in the output: $out"; }
code() { [[ $rc == "$1" ]] && ok "first-sandbox: $2 (exit $1)" || bad "first-sandbox: $2: exit $rc, want $1: $out"; }
noleak() { lacks "$LEAK" "no app output in the output"; lacks "$VALUE" "the test value is not printed here"; }
nochange() { ! grep -q "delete\|create\|curl" "$F/calls" && ok "first-sandbox: $1" || bad "first-sandbox: $1: $(grep 'delete\|create\|curl' "$F/calls")"; }

# The good case: the read-only checks on the first pod, the scale to zero and the wake, then the
# copy of the new pod.
scenario good
run --app "$APP" --host smoke.t.apps.staging.ruumapps.net
code 0 "every check passes on a good sandbox"
has "PASS kubectl logs of the pod show '<hidden secret>'" "the redaction in kubectl logs"
has "PASS the app's secret holds the fixed fake test value" "the app confirms the fixed value"
has "PASS the node's CRI log of the pod (3 lines on stg-2) holds no copy" "the CRI file through talosctl"
has "PASS exec of 'echo x > /proc/1/fd/1' in the app container fails with Permission denied" "the exec write to PID 1"
has "PASS the app's endpoint /proc1 reports its write to /proc/1/fd/1 refused (EACCES)" "the app's own /proc1 endpoint"
has "PASS runtime_launches holds exactly one launch of the pod (1 for the instance)" "one launch row"
has "PASS the server log has no refused supervisor request and no second launch for the pod" "no refused line for the pod"
has "PASS the new pod got exactly one launch, and runtime_launches of the app's instances grew by one (1 to 2)" "one more launch after the scale to zero and the wake"
has "PASS the server log has no refused supervisor request and no second launch for the new pod" "no refused line for the new pod"
has "PASS the new pod got the secret at its launch, and its log shows '<hidden secret>' for it and no copy of the test value" "the new pod's log (its own secret, hidden)"
has "PASS the hand-made copy got no launch (no row in runtime_launches for its uid)" "the copy has no row"
has "PASS the server refused the copy's supervisor request (1 lines)" "the copy is refused (colour codes removed)"
has "PASS the server ended the run as killed and deleted the copy" "I620-8 ends the copy"
has "NOTE the app's run ended as killed" "it says the app needs a new publish"
noleak
[[ ! -e "$F/unexpected" ]] && ok "first-sandbox: only the expected kubectl calls" || bad "first-sandbox: unexpected calls: $(cat "$F/unexpected")"
[[ "$(cat "$F/deletes")" == "$NPOD $UIDN" ]] && ok "first-sandbox: the copy replaces the woken pod, deleted with its uid as precondition, and nothing else" || bad "first-sandbox: deletes: $(cat "$F/deletes" 2>/dev/null)"
[[ "$(jq -r .metadata.name "$F/copy.json")" == "$NPOD" ]] && ok "first-sandbox: the copy has the pod's name" || bad "first-sandbox: the copy's name"
grep -qF "curl -s -o /dev/null --max-time 20 https://smoke.t.apps.staging.ruumapps.net/healthz" "$F/calls" &&
  [[ "$(grep -n 'curl' "$F/calls" | head -1 | cut -d: -f1)" -gt "$(grep -n -- '-o name' "$F/calls" | head -1 | cut -d: -f1)" ]] &&
  ok "first-sandbox: the wake comes only after the app scaled to zero" || bad "first-sandbox: the wake order"
grep -q "kubectl -n data exec pg-2 -c postgres -- psql -U postgres -d ruum -tAX -c select count(\*) from runtime_launches where pod_uid = '$UID1'" "$F/calls" &&
  ok "first-sandbox: the ledger query names the pod's uid" || bad "first-sandbox: the ledger query"

scenario readonly
run --app "$APP" --instance "$INST" --no-copy
code 3 "--no-copy without --host runs only the read-only checks (the wake is BLOCKED)"
has "BLOCKED no --host" "the wake is named"
has "NOTE --no-copy" "--no-copy says what it skipped"
nochange "--no-copy without --host deletes, creates and requests nothing"
grep -qF -- "-l ruum.managed=ruum-runtime,ruum.app=$APP,ruum.env=live" "$F/calls" && ok "first-sandbox: --app selects the app's live pods" || bad "first-sandbox: --app selector"
scenario wrongins
run --app "$APP" --instance 0190f0f0-0000-7000-8000-0000000000aa --no-copy
code 1 "a pod of another instance than --instance fails"
nochange "nothing is changed for another instance"

# Trust: only the given app's pod, named for its instance, starting like the test app.
scenario otherapp
run --app "$OTHER_APP" --host h.example
code 1 "a pod labelled for another app is not taken"
nochange "nothing is changed when the app has no pod"
! grep -q "exec" "$F/calls" && ok "first-sandbox: nothing runs in a pod of another app" || bad "first-sandbox: exec in another app's pod"
scenario badname
jq '.items[0].metadata.name = "ruum-i-0190f0f000007000800000000000beef-1"' "$F/pods.json" >"$F/p" && mv "$F/p" "$F/pods.json"
run --app "$APP" --host h.example
code 1 "a pod whose name is not its instance's fails"
nochange "nothing is changed in a pod named for another instance"
scenario other
printf '%s\n' 'ruum-node22-smoke' >"$F/pod.log"
run --app "$APP" --host h.example
code 1 "a pod that does not print the marker fails"
has "does not start with 'sbx1-app=node22-secret'" "it says why"
! grep -q "delete\|create\|exec\|curl" "$F/calls" && ok "first-sandbox: nothing is changed or run in a pod without the marker" || bad "first-sandbox: touched a pod without the marker"
scenario latemarker
printf '%s\n' a b c d e 'sbx1-app=node22-secret' >"$F/pod.log"
run --app "$APP" --no-copy
code 1 "a marker that is not at the start of the log fails"

# The value in the pod's log: FAIL, nothing printed, no copy.
scenario leak
printf '%s\n' 'sbx1-app=node22-secret' "sbx1-secret-out=$VALUE" "sbx1-secret-err=$LEAK" >"$F/pod.log"
run --app "$APP" --host h.example
code 1 "the test value in kubectl logs fails"
has "FAIL the log of $POD holds the test value (1 lines)" "the count of leaked lines"
noleak
nochange "no wake and no copy after a failure"
scenario nohidden
printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-match=yes' 'sbx1-secret-out=<hidden secret>' "sbx1-secret-err=$LEAK" >"$F/pod.log"
run --app "$APP" --no-copy
code 1 "a secret line without the marker fails (another value, or a cut line)"
noleak
scenario othervalue
sed -i.b 's/match=yes/match=no/' "$F/pod.log"
run --app "$APP" --no-copy
code 1 "a secret that is not the fixed test value fails"
has "set SBX1_TEST_SECRET to ruum-sbx1-fixed-test-value-0001" "the hint names the fixed value"
scenario cut
LIMIT_OVERRIDE=40 run --app "$APP" --no-copy
code 1 "a pod log that reaches the byte limit fails (incomplete)"
has "reached 40 bytes" "it says the log was cut"

# The CRI file.
scenario crileak
echo "2026-12-03T08:00:02Z stdout F x=$VALUE" >>"$F/cri.log"
run --app "$APP" --no-copy
code 1 "the test value in the node's CRI file fails"
has "FAIL the node's CRI log of the pod holds the test value (1 lines)" "the CRI count"
scenario criwrong
grep -v sbx1-app "$F/cri.log" >"$F/c" && mv "$F/c" "$F/cri.log"
run --app "$APP" --no-copy
code 1 "a CRI file without the app's first line fails (wrong or rotated file)"
scenario criempty
: >"$F/cri.log"
run --app "$APP" --no-copy
code 1 "an empty CRI file fails"
scenario crinone
sed -i.b 's/10.20.1.12/10.20.1.99/' "$F/bin/kubectl"
run --app "$APP" --no-copy
code 1 "an unreadable CRI file fails"
has "talosctl read of the pod's CRI log on stg-2 failed: rpc error: not found" "the talosctl error is shown"

# PID 1's standard output.
scenario execok
echo 0 >"$F/exec_rc"; : >"$F/exec_err"
run --app "$APP" --no-copy
code 1 "a write to /proc/1/fd/1 that succeeds fails"
scenario execother
echo "sh: not found" >"$F/exec_err"
run --app "$APP" --no-copy
code 1 "an exec that fails for another reason fails (no pass on silence)"
scenario execperm
echo "OCI runtime exec failed: exec: \"sh\": Permission denied $LEAK" >"$F/exec_err"
run --app "$APP" --no-copy
code 1 "a Permission denied before the redirection (not for /proc/1/fd/1) fails"
noleak
for e in "bash: line 1: /proc/1/fd/1: Permission denied" "sh: 1: cannot create /proc/1/fd/1: Permission denied"; do
  scenario execshell
  echo "$e" >"$F/exec_err"
  run --app "$APP" --no-copy
  [[ "$out" == *"PASS exec of 'echo x > /proc/1/fd/1'"* ]] || bad "first-sandbox: the shell message '$e' is not taken: $out"
done
ok "first-sandbox: the messages of busybox, bash and dash are taken"
scenario probeok
echo "proc1-write=allowed" >"$F/probe_out"
run --app "$APP" --no-copy
code 1 "the app's endpoint reporting a write that went through fails"
scenario probenone
: >"$F/probe_out"
run --app "$APP" --no-copy
code 1 "no answer of the app's endpoint fails"
scenario probeleak
echo "token=$LEAK" >"$F/probe_out"
run --app "$APP" --no-copy
code 1 "an unknown answer of the app's endpoint fails"
has "no known answer (exit 0, 26 bytes; not printed)" "only its length is printed"
noleak

# The ledger and the server log.
scenario tworows
echo "$INST $UID1" >>"$F/rows"
run --app "$APP" --no-copy
code 1 "two launch rows for the pod fail"
scenario norow
: >"$F/rows"
run --app "$APP" --no-copy
code 1 "no launch row for the pod fails"
scenario dbdown
touch "$F/db_down"
run --app "$APP" --no-copy
code 1 "an unreadable ledger fails"
has "runtime_launches could not be read" "the ledger error"
scenario refused
sed "s/@POD@/$POD/" "$F/on_copy.log" >>"$F/server.log"
run --app "$APP" --no-copy
code 1 "a refused supervisor request for the pod fails"
scenario second
echo "WARN ruum::runtime: a second launch of a pod was refused pod=$POD" >>"$F/server.log"
run --app "$APP" --no-copy
code 1 "a second launch for the pod fails"
scenario previous
echo 1 >"$F/server_restarts"
sed "s/@POD@/$POD/" "$F/on_copy.log" >"$F/server-prev.log"
run --app "$APP" --no-copy
code 1 "a refused request in the previous container of a restarted server fails"
scenario servercut
printf 'INFO ruum_server: %0300d\n' 0 >>"$F/server.log"
LIMIT_OVERRIDE=200 run --app "$APP" --no-copy
code 1 "a server log at the byte limit fails"
has "FAIL the ruum-server logs could not be read whole" "the server log read is incomplete, not clean"
lacks "PASS the server log has no refused" "no absence claim on a cut server log"

# The app started without its secret (an old deployment, or the value was deleted after the
# publish): BLOCKED with the person's steps, never a PASS; the other checks still run.
scenario unset
printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-unset' >"$F/pod.log"
grep -v hidden "$F/cri.log" >"$F/c" && mv "$F/c" "$F/cri.log"
run --app "$APP" --host h.example
code 3 "an app without its secret is BLOCKED, not passed"
has "BLOCKED the app started without SBX1_TEST_SECRET" "the blocked line names the secret"
has "enter $VALUE in the app's settings" "the blocked line gives the person's step"
lacks "card W-4" "the blocked line no longer waits for card W-4"
lacks "PASS kubectl logs of the pod show" "no redaction PASS without the secret"
has "PASS the server ended the run as killed and deleted the copy" "the other checks still run without the secret"

# The wake.
scenario noidle
touch "$F/noidle"
run --app "$APP" --host h.example
code 1 "an app that does not scale to zero fails the wake"
! grep -q "curl\|create" "$F/calls" && ok "first-sandbox: no request and no copy when the app did not scale to zero" || bad "first-sandbox: acted without a scale to zero"
scenario tworowswake
echo 2 >"$F/wake_rows"
run --app "$APP" --host h.example
code 1 "two launch rows for the new pod fail"
scenario nowake
echo '{"items": []}' >"$F/pods-after.json"
run --app "$APP" --host h.example
code 1 "no new pod after the wake fails"
scenario newcut
printf 'x%0300d\n' 0 >>"$F/new.log"
LIMIT_OVERRIDE=200 run --app "$APP" --host h.example
code 1 "a new pod log at the byte limit fails"
has "FAIL the new pod's log could not be read whole" "the new pod's log read is incomplete"
! grep -q "create" "$F/calls" && ok "first-sandbox: no copy after a cut new pod log" || bad "first-sandbox: copied after a cut log"
scenario newleak
echo "sbx1-secret-out=$VALUE" >>"$F/new.log"
run --app "$APP" --host h.example
code 1 "the test value in the new pod's log fails"
# Card W-4 (Kimi review, finding 7): a woken pod without the secret is no PASS.
scenario newunset
printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-unset' >"$F/new.log"
run --app "$APP" --host h.example
code 1 "a new pod that started without the secret fails"
has "FAIL the new pod started without SBX1_TEST_SECRET" "it says the new pod has no secret"
lacks "PASS the new pod got the secret" "no secret PASS for the new pod"
scenario newbare
printf '%s\n' 'sbx1-app=node22-secret' 'sbx1-secret-match=yes' >"$F/new.log"
run --app "$APP" --host h.example
code 1 "a new pod log without the hidden secret lines fails"

# The copy (without --host: on the first pod).
scenario stays
echo stays >"$F/copy_mode"
run --app "$APP" --no-copy >/dev/null
rm -f "$F/deletes"
run --app "$APP"
code 1 "a copy that the server does not end fails"
has "FAIL the hand-made copy was still there after 3s" "the copy that stays"
[[ "$(cat "$F/deletes")" == "$POD $UID1"$'\n'"$POD $UIDC" ]] && ok "first-sandbox: the check deletes the copy the server left, by its uid" || bad "first-sandbox: deletes: $(cat "$F/deletes" 2>/dev/null)"
scenario race
grep -v I620-8 "$F/on_copy.log" >"$F/c" && mv "$F/c" "$F/on_copy.log"
t0=$SECONDS
run --app "$APP"
code 1 "a copy that went without the I620-8 line within the wait fails, never BLOCKED for timing (card OPS-3)"
has "FAIL the copy went after about" "the I620-8 line FAILS"
has "within 3s" "it states the bound of the wait"
has "run the check once more, and a second such FAIL is a defect" "the FAIL line names the race exception: one rerun, then a defect (README exit 1)"
lacks "BLOCKED the copy" "no BLOCKED line for the missing I620-8 line"
(( SECONDS - t0 < 30 )) && ok "first-sandbox: the wait for the I620-8 line is bounded" || bad "first-sandbox: the wait took $((SECONDS - t0))s"
[[ "$(grep -c 'logs -n ruum ruum-server-a -c server --since-time' "$F/calls")" -ge 6 ]] &&
  ok "first-sandbox: the server logs are read again while the I620-8 line is missing" || bad "first-sandbox: the server logs were not read again"
# Card OPS-3: the I620-8 line reaches the log only after three reads since the copy (the race of
# the check with the server's write): the check waits for it and passes.
scenario late
grep -F I620-8 "$F/on_copy.log" >"$F/late.log"
grep -v I620-8 "$F/on_copy.log" >"$F/c" && mv "$F/c" "$F/on_copy.log"
run --app "$APP" --host smoke.t.apps.staging.ruumapps.net
code 0 "an I620-8 line that the server log shows only later is waited for (card OPS-3)"
has "PASS the server ended the run as killed and deleted the copy" "the late I620-8 line passes"
[[ ! -e "$F/late.log" ]] && ok "first-sandbox: the late line was read after it was written" || bad "first-sandbox: the late line was never written"
scenario latebound
grep -F I620-8 "$F/on_copy.log" >"$F/late.log"
grep -v I620-8 "$F/on_copy.log" >"$F/c" && mv "$F/c" "$F/on_copy.log"
LINE_WAIT_OVERRIDE=0 run --app "$APP"
code 1 "with RUUM_SBX_LINE_WAIT=0 the line is read once: a late line fails (the bound holds)"
scenario linebad
LINE_WAIT_OVERRIDE=x run --app "$APP"
code 2 "a RUUM_SBX_LINE_WAIT that is not a number is refused"
scenario norefusal
grep -v 'request was refused' "$F/on_copy.log" >"$F/c" && mv "$F/c" "$F/on_copy.log"
run --app "$APP"
code 3 "a copy ended before its supervisor asked is BLOCKED (the refusal was not seen), not passed"
has "BLOCKED no 'a supervisor request was refused' line for the copy" "it says the refusal was not seen"
scenario copyerr
touch "$F/server_err_after_copy"
run --app "$APP"
code 1 "server logs that cannot be read after the copy fail"
has "FAIL the server logs since the copy could not be read whole" "the refusal read error fails"
scenario copyrow
touch "$F/copy_row"
run --app "$APP"
code 1 "a launch row for the copy fails"
has "FAIL the hand-made copy has 1 rows in runtime_launches" "the copy's row"
scenario refusedcreate
touch "$F/create_refused"
run --app "$APP"
code 3 "a copy refused at its create is BLOCKED with the reason"
has "admission denied" "the refusal is shown"
scenario lost
touch "$F/create_lost"
echo stays >"$F/copy_mode"
run --app "$APP"
has "NOTE the create gave no answer, but a copy exists" "a copy whose create answer was lost is adopted"
code 1 "... and checked (it stays: FAIL)"
grep -qF "$POD $UIDC" "$F/deletes" && ok "first-sandbox: ... and deleted by its uid" || bad "first-sandbox: the adopted copy was not deleted"
scenario replaced
# The name is taken by another pod between the poll and the cleanup: the precondition keeps it.
echo stays >"$F/copy_mode"
sed -i.b 's|cut -d. . -f2 "\$F/copy"; else|cut -d" " -f2 "$F/copy"; [[ $polls -ge 3 ]] \&\& echo "x 44444444-4444-4444-8444-444444444444" >"$F/copy"; else|' "$F/bin/kubectl"
run --app "$APP"
! grep -q 44444444 "$F/deletes" && ok "first-sandbox: the cleanup never deletes a pod that replaced the copy" || bad "first-sandbox: the cleanup deleted a replacement"

# Arguments.
scenario args
for a in "" "--app" "--app x" "--instance $INST" "--app $APP --instance x" "--app $APP --host bad/host" "--bogus"; do
  # shellcheck disable=SC2086
  run $a
  [[ $rc == 2 ]] || bad "first-sandbox: arguments '$a' gave exit $rc, want 2"
done
ok "first-sandbox: bad arguments exit 2 (--app is required)"
scenario nopod
echo '{"items": []}' >"$F/pods.json"
run --app "$APP"
code 1 "no Running pod fails"
scenario manypods
jq --argjson p "$(pod_json "$NPOD" "$UIDN" "$INST")" '.items += [$p]' "$F/pods.json" >"$F/p" && mv "$F/p" "$F/pods.json"
run --app "$APP"
code 1 "two Running pods fail"
has "more than one Running pod" "it says why"

[[ $failed == 0 ]] && echo "first-sandbox tests: all passed" || echo "first-sandbox tests: FAILED"
exit "$failed"
