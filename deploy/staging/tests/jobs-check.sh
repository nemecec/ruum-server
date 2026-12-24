#!/usr/bin/env bash
# Tests of ops/jobs-check.sh (card JOBS-1), offline with a fake kubectl and curl and a fake clock (the
# fake sleep moves it on): one run of a due time passes, two, none, a run that two pods sent, a
# late run of another due time fail; one side with the credential alone fails; off says how many apps have jobs that nobody
# runs; no host SKIPs with a clear line; the stopped apps of the test space only. And the test
# app testapps/node22-job itself, with node: who may call the path of its job. Needs jq (and node).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/jobs-check.sh"
APPDIR="$HERE/../testapps/node22-job"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
F="$TMP/state"; mkdir -p "$TMP/bin" "$F"
T=11111111-1111-7111-8111-111111111111
A=22222222-2222-7222-8222-222222222222
S=33333333-3333-7333-8333-333333333333
X=44444444-4444-7444-8444-444444444444
R0=00000000-0000-7000-8000-000000000000
R1=aaaaaaaa-aaaa-7aaa-8aaa-aaaaaaaaaaa1
R2=aaaaaaaa-aaaa-7aaa-8aaa-aaaaaaaaaaa2
START=1800000000 DUE=1800000100

deploy_json() { # deploy_json <container> <name=value>...
  local c="$1" env="" kv; shift
  for kv in "$@"; do env+="{\"name\":\"${kv%%=*}\",\"value\":\"${kv#*=}\"},"; done
  printf '{"spec":{"template":{"spec":{"containers":[{"name":"%s","env":[%s]}]}}}}' "$c" "${env%,}"
}
cat >"$TMP/bin/date" <<'FAKE'
#!/usr/bin/env bash
[[ "$*" == +%s ]] && exec cat "$FAKE_STATE/now"
exec /bin/date "$@"
FAKE
cat >"$TMP/bin/sleep" <<'FAKE'
#!/usr/bin/env bash
echo $(($(cat "$FAKE_STATE/now") + ${1%%.*})) >"$FAKE_STATE/now.new"; mv "$FAKE_STATE/now.new" "$FAKE_STATE/now"
FAKE
cat >"$TMP/bin/curl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"; now="$(cat "$F/now")"
echo "$*" >>"$F/curl-calls"
if [[ "$*" == *"-X POST"*"/jobs/tick" ]]; then
  # outside-cut: how many of the next calls break off after the status.
  printf '%s' "$(cat "$F/outside")"; n="$(cat "$F/outside-cut" 2>/dev/null || echo 0)"
  ((n > 0)) || exit 0
  echo $((n - 1)) >"$F/outside-cut"; exit 28
fi
[[ -f "$F/app-down" ]] && exit 7
# runs: "<time> <run>" lines; the app shows those that have come.
# reboot-at: the app restarts then, and its list starts again.
b=0; [[ ! -f "$F/reboot-at" ]] || ((now < $(cat "$F/reboot-at"))) || b="$(cat "$F/reboot-at")"
jq -Rn --argjson now "$now" --argjson b "$b" '{app: "ruum-node22-job", boot: "b\($b)", runs: [inputs | split(" ") | select((.[0] | tonumber) <= $now and (.[0] | tonumber) >= $b) | {run: .[1], at: (.[0] | tonumber)}], refused: 0}' <"$F/runs" |
  if [[ -f "$F/no-place" ]]; then printf '<!doctype html><meta charset="utf-8"><title>503</title><p>This app cannot start right now: its space runs the most apps it can at the same time. Try again in a few minutes.</p>\n503'
    [[ "$(cat "$F/no-place")" == always ]] || rm "$F/no-place"
  else cat; [[ "$*" != *'%{http_code}'* ]] || printf '\n200'; fi
FAKE
cat >"$TMP/bin/kubectl" <<'FAKE'
#!/usr/bin/env bash
F="$FAKE_STATE"; a="$*"; now="$(cat "$F/now")"
echo "$a" >>"$F/calls"
[[ -f "$F/net" && "$a" == *"$(cat "$F/net")"* ]] && { echo "Unable to connect to the server: net/http: TLS handshake timeout" >&2; exit 1; }
case "$a" in
  "-n ruum get deployment ruum-server -o json") cat "$F/d-server" ;;
  "-n ruum get deployment ruum-runtime-api --ignore-not-found -o name") [[ ! -f "$F/d-rt" ]] || echo deployment.apps/ruum-runtime-api ;;
  "-n ruum get deployment ruum-runtime-api -o json") cat "$F/d-rt" ;;
  "-n data get cluster pg -o jsonpath={.status.currentPrimary}") echo pg-1 ;;
  "-n ruum get pods -l app=ruum-runtime-api -o json")
    r=0; [[ ! -f "$F/restart-at" ]] || ((now < $(cat "$F/restart-at"))) || r=1
    # rt-pods: "<uid> <Ready: True or False>" lines; pod-gone-at: the second pod is gone then.
    jq -Rn --argjson r "$r" --arg gone "$([[ -f "$F/pod-gone-at" ]] && ((now >= $(cat "$F/pod-gone-at"))) && echo u2)" '{items: [inputs | split(" ") | select(.[0] != $gone)
      | {metadata: {uid: .[0]}, status: {conditions: [{type: "Ready", status: .[1]}], containerStatuses: [{restartCount: (if .[0] == "u2" then $r else 0 end)}]}}]}' <"$F/rt-pods" ;;
  "-n ruum logs -l app=ruum-runtime-api "*) while read -r t line; do ((t > now)) || echo "$line"; done <"$F/rt-log" |
    if [[ -f "$F/rotate-at" ]] && ((now >= $(cat "$F/rotate-at"))); then tail -n 0; else cat; fi ;;
  "-n ruum logs -l app=ruum-server "*) cat "$F/server-log" ;;
  "-n ruum-apps get pods -l ruum.managed=ruum-runtime,ruum.tenant="*) cat "$F/pods" ;;
  "-n data exec pg-1 -c postgres -- env PGOPTIONS=-c default_transaction_read_only=on psql "*)
    case "$a" in
      *"select count(*) from app_deployments"*) cat "$F/unrun" ;;
      *"from ruum_app_host_lookup('team', 'jobs')"*) echo "$FAKE_T $FAKE_A" ;;
      *"a.tenant_id = '$FAKE_T' and (n.trashed_at is not null"*) cat "$F/stopped"; [[ ! -f "$F/stopped-next" ]] || mv "$F/stopped-next" "$F/stopped" ;;
      *"next_due"*"tenant_id = '$FAKE_T' and app_node_id = '$FAKE_A'"*)
        d="$(cat "$F/due")" step="$(cat "$F/step")"; while ((now >= d && step > 0)); do d=$((d + step)); done; [[ -f "$F/no-row" ]] || echo "$d $now" ;;
      *) echo "fake psql: unexpected $a" >&2; exit 1 ;;
    esac ;;
  *) echo "fake kubectl: unexpected $a" >&2; exit 1 ;;
esac
FAKE
chmod +x "$TMP/bin/"*

JOBS=RUUM_RUNTIME_JOBS_TOKEN_FILE=/x
# stopped: a suspended and a trashed app in the space; newpod <when>: a sandbox made then.
stopped() { printf '%s suspended\n%s trashed\n' $S $X >"$F/stopped"; }
newpod() { printf '{"items":[{"metadata":{"creationTimestamp":"%s"}}]}' "$(jq -rn --argjson t "$1" '$t | todateiso8601')" >"$F/pods"; }
# sent <when> <app> <due> <run>: a line in the runtime API's log from <when> on.
sent() { printf '%s {"timestamp":"%s","level":"INFO","fields":{"message":"a job run starts","tenant":"%s","app":"%s","job":"tick","run":"%s","due":%s}}\n' "$1" "$1" "$T" "$2" "$4" "$3" >>"$F/rt-log"; }
reset() {
  rm -rf "${F:?}"/*
  echo $START >"$F/now"; echo $DUE >"$F/due"; echo 300 >"$F/step"; echo 0 >"$F/unrun";
  deploy_json server RUUM_APPS_DOMAIN=apps.ruum.test $JOBS >"$F/d-server"
  deploy_json runtime-api A=b $JOBS >"$F/d-rt"
  printf 'u1 True\nu2 True\n' >"$F/rt-pods"
  printf '403' >"$F/outside"; : >"$F/stopped"; : >"$F/server-log"
  printf '%s %s\n' $((START - 200)) $R0 $((DUE + 3)) $R1 >"$F/runs"
  : >"$F/rt-log"; sent $((START - 200)) $A $((START - 200)) $R0; sent $((DUE + 3)) $A $DUE $R1
  printf '{"items":[]}' >"$F/pods"
}
run() { # run [<host>]
  rc=0
  out="$(PATH="$TMP/bin:$PATH" FAKE_STATE="$F" FAKE_T="$T" FAKE_A="$A" RUUM_JOBS_HOST="${1-jobs.team.apps.ruum.test}" RUUM_JOBS_POLL=15 KUBE_READ_PAUSE=0 bash "$CHECK" 2>&1)" || rc=$?
  last="$(tail -n 1 <<<"$out")"
}
want() { # want <rc> <last line> <text in the output> <what>
  [[ "$rc" == "$1" && "$last" == "$2" && "$out" == *"$3"* ]] && ok "$4" || { bad "$4 (exit $rc)"; sed 's/^/     /' <<<"$out"; }
}
PASSED='jobs-check: all checks passed'

reset; run
want 0 "$PASSED" 'started one run' "one run of the due time passes"
[[ "$out" == *"PASS jobs: the app got this run once"* && "$out" == *"SKIP jobs: no suspended app"* && "$out" == *"SKIP jobs: no trashed app"* && "$out" == *"refused by the app (403)"* ]] &&
  ok "it names the app's run, the refused outside call and the kinds of stopped apps that are not there" || bad "the lines of a good run: $out"
(($(cat "$F/now") >= DUE + 290)) && ok "it looks for a second run until no replica can still start one" || bad "it stopped at $(cat "$F/now"), too early for a second run"
# Kimi review 4 of JOBS-1: a claim whose answer got lost starts its run after 150 seconds; and the log
# of a pod that restarted is gone.
reset; : >"$F/rt-log"; sent $((DUE + 152)) $A $DUE $R1; printf '%s %s\n' $((DUE + 187)) $R1 >"$F/runs"; run
want 0 "$PASSED" 'the app got this run once' "a run that was claimed again after a lost answer passes"
# Kimi review 5 of JOBS-1: the same for the list of an app that restarted.
reset; echo $((DUE + 30)) >"$F/reboot-at"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'the test app restarted' "an app that restarts after the run makes the check incomplete, not failed"
reset; echo $((DUE + 30)) >"$F/reboot-at"; printf '%s %s\n' $((DUE + 60)) $R1 >>"$F/runs"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'the test app restarted' "and one that got the run before and after its restart never passes"
# Kimi review 6 of JOBS-1: a rotated log no longer holds the first of two starts.
reset; printf '%s %s\n' $((DUE + 2)) $R2 >>"$F/runs"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'the app got 1 runs that the runtime API'"'"'s logs do not name' "a run in the app that no log names makes the check incomplete, never passed"
# Kimi review 7 of JOBS-1: the only start line is gone, but the app got the run.
reset; : >"$F/rt-log"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'do not name' "a run whose start line is gone is incomplete, not a failure"
# Kimi review 9 of JOBS-1: lines that rotate away during the watch still count.
reset; echo $((DUE + 60)) >"$F/rotate-at"; run
want 0 "$PASSED" 'the app got this run once' "a start line that rotated away before the end still counts"
reset; echo $((DUE + 60)) >"$F/rotate-at"; stopped; sent $((DUE + 4)) $S $DUE $R2; run
want 1 'jobs-check: FAILED' "the suspended app $S got a run" "so does the start of a suspended app"
reset; echo $((DUE + 30)) >"$F/restart-at"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'was replaced or restarted' "a runtime API pod that restarts meanwhile makes the check incomplete, never passed"
reset; printf '%s %s\n' $((DUE + 285)) $R1 $((DUE + 300)) $R1 >"$F/runs"; run
want 1 'jobs-check: FAILED' "the app got the run of the due time $DUE 2 times" "it watches 20 seconds more after a run that came late"
reset; sent $((DUE + 14)) $A $DUE $R2; printf '%s %s\n' $((DUE + 14)) $R2 >>"$F/runs"; run
want 1 'jobs-check: FAILED' 'started 2 runs in all runtime API pods together, want 1' "a second run of the due time fails"
# Kimi review 3 of JOBS-1: a second replica may still wake the app when the first run has ended.
reset; sent $((DUE + 85)) $A $DUE $R2; printf '%s %s\n' $((DUE + 85)) $R2 >>"$F/runs"; run
want 1 'jobs-check: FAILED' 'started 2 runs in all runtime API pods together, want 1' "a second run long after the first one fails"
# The run of the next due time, which starts while the check ends: the app is read before the logs, so
# each run that it names is in them.
reset; sent $((DUE + 280)) $A $((DUE + 300)) $R2; printf '%s %s\n' $((DUE + 281)) $R2 >>"$F/runs"; run
want 0 "$PASSED" 'the app got this run once' "a run of the next due time changes nothing"
last_app="$(grep -n '/jobs$' "$F/curl-calls" | wc -l)"; [[ "$last_app" -gt 1 ]] &&
  awk '/^if ! app_runs; then fail/ { a = NR } /^if ! read_log; then unread/ { l = NR } /^if ! pods_after=/ { p = NR } END { exit !(a && a < l && l < p) }' "$CHECK" &&
  ok "the last reads come in the order app, logs, pods" || bad "the last reads are in another order"
# Kimi review 13 of JOBS-1: also when the first run came late.
reset; : >"$F/rt-log"; sent $((DUE + 150)) $A $DUE $R1; sent $((DUE + 220)) $A $DUE $R2; printf '%s %s\n' $((DUE + 175)) $R1 $((DUE + 220)) $R2 >"$F/runs"; run
want 1 'jobs-check: FAILED' 'started 2 runs in all runtime API pods together, want 1' "a second run after a late first one fails"
reset; sent $((DUE + 14)) $A $DUE $R1; run
want 1 'jobs-check: FAILED' 'started 2 runs in all runtime API pods together, want 1' "the same run from two pods fails"
reset; printf '%s %s\n' $((DUE + 9)) $R1 >>"$F/runs"; run
want 1 'jobs-check: FAILED' "the app got the run of the due time $DUE 2 times" "the same run twice in the app fails"
reset; : >"$F/rt-log"; printf '%s %s\n' $((START - 200)) $R0 >"$F/runs"; run
want 1 'jobs-check: FAILED' 'started 0 runs' "no run fails"
# Kimi review 1 of JOBS-1, finding 2: a late run of the due time before is not this one's.
reset; : >"$F/rt-log"; sent $((DUE + 3)) $A $((DUE - 300)) $R1; run
want 1 'jobs-check: FAILED' 'started 0 runs' "a late run of an earlier due time does not count for this one"
reset; sent $((DUE + 1)) $A $((DUE - 300)) $R2; printf '%s %s\n' $((DUE + 1)) $R2 >>"$F/runs"; run
want 0 "$PASSED" 'started one run' "and it does not count as a second run of this one"
reset; printf '%s %s\n' $((START - 200)) $R0 >"$F/runs"; run
want 1 'jobs-check: FAILED' "the app got the run of the due time $DUE 0 times" "a run that did not reach the app fails"
# Kimi review 2 of JOBS-1, finding 2: the start is logged before the connection.
reset; printf '%s %s\n' $((DUE + 38)) $R1 >"$F/runs"; run
want 0 "$PASSED" 'the app got this run once' "an app that listens 35 seconds after the start of the run passes"
reset; printf '%s %s\n' $((DUE + 38)) $R1 $((DUE + 50)) $R1 >"$F/runs"; run
want 1 'jobs-check: FAILED' "the app got the run of the due time $DUE 2 times" "a second request after a slow first one fails"
reset; echo 'u1 True' >"$F/rt-pods"; run
want 1 'jobs-check: FAILED' '1 runtime API pods are ready: two are needed' "one runtime API pod proves nothing"
reset; printf 'u1 True\nu2 False\n' >"$F/rt-pods"; run
want 1 'jobs-check: FAILED' '1 runtime API pods are ready: two are needed' "nor does one that is not ready next to it"
reset; echo $((DUE + 30)) >"$F/pod-gone-at"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'was replaced or restarted' "a runtime API pod that goes away meanwhile makes the check incomplete (Kimi review 11)"
reset; printf 200 >"$F/outside"; run
want 1 'jobs-check: FAILED' "answered 200, want the app's 403" "an app that lets anybody start its job fails"
# Review of OPS-12 (Kimi, finding 3): a status whose transfer broke is no answer.
reset; echo 99 >"$F/outside-cut"; run
want 1 'jobs-check: FAILED' "answered nothing whole, want the app's 403" "a 403 whose transfer always breaks does not count"
reset; echo 1 >"$F/outside-cut"; run
want 0 "$PASSED" 'refused by the app (403)' "a request from outside that broke off once is sent again"
reset; echo 0 >"$F/step"; run
want 1 'jobs-check: FAILED' 'the queue did not go on' "a queue that does not go on fails"
reset; touch "$F/no-row"; run
want 1 'jobs-check: FAILED' 'no next due time' "an app without a row in the queue fails"
# Card OPS-12: no place in the space, for a time and for ever.
reset; echo once >"$F/no-place"; run
want 0 "$PASSED" 'was asked 2 times' "a test app that waits for a place is asked again, and the check says so"
reset; echo always >"$F/no-place"; run
want 2 'jobs-check: INCOMPLETE (the test app got no place in its space: run it again when other apps of the space sleep)' 'BLOCKED jobs: the test app at jobs.team.apps.ruum.test did not start: its space runs as many apps as it may' "a test app that never gets a place is BLOCKED with the reason, no success line"
[[ "$out" != *FAIL* ]] && (($(cat "$F/now") - START >= 1320 && $(cat "$F/now") - START < 1400)) && ok "the wait for a place has a bound (22 minutes)" || bad "the wait for a place: $(($(cat "$F/now") - START)) s: $out"
reset; touch "$F/app-down"; run
want 1 'jobs-check: FAILED' 'does not answer as testapps/node22-job' "an app that does not answer fails"
# One side alone, and off.
reset; deploy_json runtime-api A=b >"$F/d-rt"; run
want 1 'jobs-check: FAILED' 'the runtime API has no scheduler' "ruum-server alone with the credential fails"
reset; rm "$F/d-rt"; run
want 1 'jobs-check: FAILED' 'the runtime API has no scheduler' "ruum-server with the credential and no runtime API fails"
reset; deploy_json server RUUM_APPS_DOMAIN=apps.ruum.test >"$F/d-server"; run
want 1 'jobs-check: FAILED' 'stopped before its last step' "the runtime API alone with the credential fails"
off() { reset; deploy_json server RUUM_APPS_DOMAIN=apps.ruum.test >"$F/d-server"; deploy_json runtime-api A=b >"$F/d-rt"; }
off; run
want 0 'jobs-check: scheduled jobs are off' '' "off on both sides says so"
[[ "$out" != *NOTE* ]] && ok "off without apps that have jobs needs no note" || bad "a note without apps: $out"
off; echo 3 >"$F/unrun"; run
want 0 'jobs-check: scheduled jobs are off' 'NOTE jobs: scheduled jobs are off, and 3 live app(s) have jobs that nobody runs' "off names the apps whose jobs nobody runs"

# No test app yet.
reset; run ''
want 0 "$PASSED (job app SKIPPED)" 'SKIP jobs: no RUUM_JOBS_HOST (STG_SMOKE_JOBS_HOST)' "without the test app: a clear SKIP line, no failure"
reset; run
grep -oE 'Ruum-User: [^ ]+' "$F/curl-calls" | cut -d. -f2 | tr '_-' '/+' | awk '{ while (length($0) % 4) $0 = $0 "="; print }' | openssl base64 -d -A | grep -qxF "{\"actor\":\"app\",\"env\":\"live\",\"sub\":\"app:$A\",\"aud\":\"app:$A\"}" &&
  ok "the request from outside carries a made-up Ruum-User of the app itself" || bad "the made-up Ruum-User: $(cat "$F/curl-calls")"
reset; run ''
[[ ! -e "$F/curl-calls" ]] && ok "without the test app nothing is called" || bad "it called $(cat "$F/curl-calls")"
reset; run "jobs.team.apps.ruum.test'; drop table x"
want 1 'jobs-check: FAILED' 'is not <app>.<space>' "an odd host is refused before any query of it"
! grep -q 'drop table' "$F/calls" && ok "no part of an odd host is in a query" || bad "an odd host reached psql"

# The scheduler is behind.
reset; echo '1 {"fields":{"message":"the scheduler has no free place for a run"}}' >>"$F/rt-log"
printf '%s\n' 'x a due time of a job was missed' 'y a due time of a job was missed' >"$F/server-log"; run
want 0 "$PASSED" 'NOTE jobs: 2 due times of jobs were missed' "missed due times are a note, not a failure"
[[ "$out" == *"had no free place for a run in 1 rounds"* ]] && ok "so are rounds without a free place" || bad "no note of the full scheduler: $out"

# The stopped apps of the space.
reset; stopped; newpod $((DUE - 3600)); sent $((DUE - 299)) $S $((DUE - 300)) $R2; run
want 0 "$PASSED" 'PASS jobs: 1 suspended app(s) with a job got no run and no sandbox' "a suspended app without a run of this due time passes"
[[ "$out" == *"PASS jobs: 1 trashed app(s) with a job got no run"* ]] && ok "so does a trashed one" || bad "the trashed app: $out"
reset; stopped; newpod $((DUE + 2)); run
want 1 'jobs-check: FAILED' "the suspended app $S got a run" "a new sandbox of a suspended app fails"
reset; stopped; sent $((DUE + 4)) $S $DUE $R2; printf '%s trashed\n' $X >"$F/stopped-next"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'was stopped or started again' "an app that is started again meanwhile makes the check incomplete, never passed (Kimi review 8)"
reset; printf '%s trashed\n' $X >"$F/stopped-next"; run
want 2 'jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)' 'was stopped or started again' "so does an app that is stopped meanwhile"
# Kimi review 10 of JOBS-1: every stopped app counts, however many there are.
reset; for i in $(seq 1 30); do printf '55555555-5555-7555-8555-0000000000%02d suspended\n' "$i"; done >"$F/stopped"; sent $((DUE + 4)) 55555555-5555-7555-8555-000000000030 $DUE $R2; run
want 1 'jobs-check: FAILED' 'the suspended app 55555555-5555-7555-8555-000000000030 got a run' "a run of the 30th stopped app fails"
! grep -F "(n.trashed_at is not null or t.state = 'suspended')" "$F/calls" | grep -qi ' limit ' && ok "the query of the stopped apps has no limit" || bad "the query of the stopped apps cuts the list"
reset; stopped; sent $((DUE + 4)) $X $DUE $R2; run
want 1 'jobs-check: FAILED' "the trashed app $X got a run" "a started run of a trashed app fails, also when it has ended"

# A read that keeps failing is not a check result.
for r in 'get deployment ruum-server' 'get deployment ruum-runtime-api' 'get cluster pg' 'logs -l app=ruum-runtime-api' 'logs -l app=ruum-server' 'ruum_app_host_lookup' 'get pods -l app=ruum-runtime-api' next_due; do
  reset; printf '%s' "$r" >"$F/net"; run
  [[ "$rc" == 2 && "$last" == 'jobs-check: INCOMPLETE'* && "$out" == *'(a cluster read, not a check result)'* && "$out" != *FAIL* ]] || bad "a lost tunnel at '$r' (exit $rc): $out"
done
ok "a cluster read that keeps failing is an ERROR line, never a FAIL"

# The texts that it counts are the code's own.
ROOT="$HERE/../../.."
grep -qF '"the scheduler has no free place for a run"' "$ROOT/crates/ruum-runtime-api/src/scheduler.rs" && grep -qF '"a job run starts"' "$ROOT/crates/ruum-runtime-api/src/scheduler.rs" &&
  grep -qF '"a due time of a job was missed"' "$ROOT/crates/ruum-core/src/apps/jobs/mod.rs" && ok "the log lines that it counts are the code's" || bad "a log line that it counts is not in the code"

# The test app itself: only the scheduler's token starts the job.
if command -v node >/dev/null; then
  cat >"$TMP/app.test.js" <<'NODE'
const { spawn } = require('child_process');
const id = '0190b6c4-a00d-7cc1-9a4b-00000000000a', other = '0190b6c4-a00d-7cc1-9a4b-00000000000b';
const me = `app:${id}`, port = String(20000 + Math.floor(Math.random() * 20000));
const app = spawn(process.execPath, [process.argv[2]], { env: { PORT: port, RUUM_AUDIENCE: me }, stdio: 'inherit' });
const tok = (c) => `h.${Buffer.from(JSON.stringify(c)).toString('base64url')}.s`;
const job = { actor: 'app', env: 'live', sub: me, aud: me };
const post = async (headers) => (await fetch(`http://127.0.0.1:${port}/jobs/tick`, { method: 'POST', headers })).status;
(async () => {
  for (let i = 0; i < 50; i++) {
    try { await fetch(`http://127.0.0.1:${port}/healthz`); break; } catch { await new Promise((r) => setTimeout(r, 100)); }
  }
  const got = [await post({ 'ruum-user': tok(job), 'ruum-request-id': 'r1' })];
  for (const c of [{ ...job, actor: 'anonymous', sub: 'anonymous:x' }, { ...job, sub: `app:${other}`, api: 'a' }, { ...job, api: 'a' }, { ...job, env: 'preview' }, { ...job, aud: `app:${other}`, sub: `app:${other}` }, { ...job, chain: [] }]) got.push(await post({ 'ruum-user': tok(c) }));
  got.push(await post({}), await post({ 'ruum-user': 'junk' }));
  const s = await (await fetch(`http://127.0.0.1:${port}/jobs`)).json();
  console.log(got.join(' '), s.app, s.runs.map((r) => r.run).join(), s.refused);
  app.kill();
})();
NODE
  got="$(node "$TMP/app.test.js" "$APPDIR/server.js" 2>&1)"
  [[ "$got" == '200 403 403 403 403 403 403 403 403 ruum-node22-job r1 8' ]] && ok "testapps/node22-job runs its job for the scheduler only" || bad "testapps/node22-job: $got"
else
  echo "skip testapps/node22-job (no node)"
fi
exit "$failed"
