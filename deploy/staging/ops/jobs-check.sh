#!/usr/bin/env bash
# The scheduled jobs of apps on the real cluster (card JOBS-1, backlog O-83, T-468, T-472). In the
# tools container with the admin kubeconfig (status.sh --checks runs it through tool.sh; release.sh
# needs its last line):
#
#   deploy/staging/tool.sh env RUUM_JOBS_HOST=<host of testapps/node22-job> \
#     bash deploy/staging/ops/jobs-check.sh
#
# 1. Both sides: ruum-server and the runtime API have the scheduler's credential, or none has it. One
#    side alone is a FAIL (apps would deploy with jobs that nobody runs, or a deploy stopped before its
#    last step). Both off (jobs.enabled false of charts/ruum, or a release from before the card): the
#    last line says so, with a NOTE when apps are live whose jobs do not run.
# 2. The scheduler keeps up: a NOTE when a runtime API pod had no free place for a run, or when
#    due times were missed, in the last 24 hours of the pods' logs (backlog T-472).
# 3. With RUUM_JOBS_HOST, the test app (README "Scheduled jobs on staging"; it has a job every 5
#    minutes), with at least two ready runtime API pods, the same ones before and after:
#    - a request from outside to the job's path gets the app's 403 (backlog T-470);
#    - the next due time starts exactly one run: one line "a job run starts" with this due time in the
#      logs of all runtime API pods together, and the app got that run once;
#    - the queue has gone on to the next due time.
#    It waits for the due time, so it takes up to about 11 minutes.
#    Without the setting: a SKIP line, and the last line says "(job app SKIPPED)".
# 4. In the test app's own space (an operator tool looks at no other space's apps; decisions 0004,
#    0005): apps with a job that are suspended or in the trash get no run and no sandbox at that due
#    time. None there: a SKIP line for each kind.
#
# It writes nothing. Prints PASS/FAIL/NOTE/SKIP/BLOCKED/ERROR lines. Exit 1 on a FAIL, else 2 on an ERROR line
# (a cluster read that kept failing, not a check result; card OPS-8) or when the test app got no place in
# its space (BLOCKED with the reason, no success line; card OPS-12). No token is read or printed.
# Tests: tests/jobs-check.sh (offline, a fake kubectl).
set -uo pipefail
# shellcheck source=kube-read.sh
. "$(dirname "${BASH_SOURCE[0]}")/kube-read.sh"
# shellcheck source=app-call.sh
. "$(dirname "${BASH_SOURCE[0]}")/app-call.sh"
trap kread_cleanup EXIT
HOST="${RUUM_JOBS_HOST:-}"
# The longest wait for a due time (the job's 5 minutes and some room), then how long its runs are
# watched, always, and how long after the first run at least. WATCH is longer than CLAIM_LEASE,
# WAKE_LIMIT and CONNECT_LIMIT of crates/ruum-core/src/apps/jobs/mod.rs together (280 seconds): a
# claim whose answer got lost comes back after its lease. The platform may start a due time up to 10
# minutes late; this check wants the run in the app within WATCH. It ends before the next due time.
DUE_WAIT="${RUUM_JOBS_DUE_WAIT:-330}"
WATCH="${RUUM_JOBS_WATCH:-290}"
AGAIN_WAIT="${RUUM_JOBS_AGAIN_WAIT:-20}"
POLL="${RUUM_JOBS_POLL:-5}"
UUID_RE='[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
SLUG_RE='^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
failed=0 readerr=0 tested=skipped busy=0
pass() { printf 'PASS jobs: %s\n' "$*"; }
fail() { printf 'FAIL jobs: %s\n' "$*"; failed=1; }
note() { printf 'NOTE jobs: %s\n' "$*"; }
skip() { printf 'SKIP jobs: %s\n' "$*"; }
unread() { printf 'ERROR jobs: %s (a cluster read, not a check result)\n' "$*"; readerr=1; }
finish() {
  if [[ $failed != 0 ]]; then echo "jobs-check: FAILED"; exit 1
  elif [[ $busy != 0 ]]; then echo "jobs-check: INCOMPLETE (the test app got no place in its space: run it again when other apps of the space sleep)"; exit 2
  elif [[ $readerr != 0 ]]; then echo "jobs-check: INCOMPLETE (a cluster read failed, not a check result: run it again)"; exit 2
  elif [[ "${1:-}" == off ]]; then echo "jobs-check: scheduled jobs are off"
  elif [[ $tested == skipped ]]; then echo "jobs-check: all checks passed (job app SKIPPED)"
  else echo "jobs-check: all checks passed"
  fi
  exit 0
}

# sql QUERY: the platform database, read-only, as the operator (the primary of the data cluster).
primary=""
sql() {
  kread kubectl -n data exec "$primary" -c postgres -- env PGOPTIONS='-c default_transaction_read_only=on' psql -U postgres -d ruum -tAX -v ON_ERROR_STOP=1 -c "$1"
}

# 1. Both sides.
# has_jobs DEPLOYMENT CONTAINER: "yes" or "no"; exit 1 when it cannot be read.
has_jobs() {
  local json
  json="$(kread --nonempty kubectl -n ruum get deployment "$1" -o json)" || return 1
  jq -r --arg c "$2" '[.spec.template.spec.containers[] | select(.name == $c) | (.env // [])[] | select(.name == "RUUM_RUNTIME_JOBS_TOKEN_FILE")] | if length > 0 then "yes" else "no" end' <<<"$json"
}
if ! core="$(has_jobs ruum-server server)"; then unread "could not read the Deployment ruum/ruum-server: $(kread_err)"; finish; fi
if ! names="$(kread kubectl -n ruum get deployment ruum-runtime-api --ignore-not-found -o name)"; then
  unread "could not look for the Deployment ruum/ruum-runtime-api: $(kread_err)"; finish
fi
scheduler=no
if [[ -n "${names//[[:space:]]/}" ]] && ! scheduler="$(has_jobs ruum-runtime-api runtime-api)"; then
  unread "could not read the Deployment ruum/ruum-runtime-api: $(kread_err)"; finish
fi
if ! primary="$(kread --nonempty kubectl -n data get cluster pg -o 'jsonpath={.status.currentPrimary}')" || [[ ! "$primary" =~ ^pg-[0-9]+$ ]]; then
  unread "could not read the primary of the data cluster: $(kread_err)"; finish
fi
LIVE_JOBS="from app_deployments d join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id and a.live_deployment_id = d.id
  join nodes n on n.tenant_id = a.tenant_id and n.id = a.node_id
  left join typed_nodes t on t.tenant_id = a.tenant_id and t.node_id = a.node_id
  where d.environment = 'live' and d.state = 'live' and d.manifest ? 'jobs' and d.manifest->'jobs' <> '{}'::jsonb"
case "$core $scheduler" in
  "yes yes") pass "ruum-server takes apps with scheduled jobs, and the runtime API runs them" ;;
  "yes no") fail "ruum-server takes apps with jobs, but the runtime API has no scheduler: nobody runs them"; finish ;;
  "no yes") fail "the runtime API has the scheduler, but ruum-server takes no jobs: a deploy stopped before its last step (ops/deploy-chart.sh step 3c); run deploy.sh again"; finish ;;
  "no no")
    if ! n="$(sql "select count(*) $LIVE_JOBS and n.trashed_at is null")" || [[ ! "$n" =~ ^[0-9]+$ ]]; then
      unread "could not count the live apps with jobs: $(kread_err)"
    elif [[ "$n" != 0 ]]; then
      note "scheduled jobs are off, and $n live app(s) have jobs that nobody runs"
    fi
    finish off ;;
esac

# 2. The scheduler keeps up.
# logged APP TEXT: how many lines of the pods' logs of the last 24 hours hold TEXT.
logged() {
  local log
  log="$(kread kubectl -n ruum logs -l "app=$1" --since=24h --tail=-1 --prefix=false)" || return 1
  grep -cF -- "$2" <<<"$log" || true
}
if ! full="$(logged ruum-runtime-api 'the scheduler has no free place for a run')"; then
  unread "could not read the runtime API's log: $(kread_err)"
elif [[ "$full" != 0 ]]; then
  note "a runtime API pod had no free place for a run in $full rounds of the last 24 hours: due times of other apps start late (backlog T-472)"
fi
if ! missed="$(logged ruum-server 'a due time of a job was missed')"; then
  unread "could not read the log of ruum-server: $(kread_err)"
elif [[ "$missed" != 0 ]]; then
  note "$missed due times of jobs were missed in the last 24 hours (more than 10 minutes late; backlog T-472)"
fi

# 3. The test app.
if [[ -z "$HOST" ]]; then
  skip "no RUUM_JOBS_HOST (STG_SMOKE_JOBS_HOST), the host of testapps/node22-job: that a due job starts once is not tested on the cluster (README \"Scheduled jobs on staging\")"
  finish
fi
tested=yes
if ! server="$(kread --nonempty kubectl -n ruum get deployment ruum-server -o json)"; then unread "could not read the Deployment ruum/ruum-server: $(kread_err)"; finish; fi
domain="$(jq -r '.spec.template.spec.containers[] | select(.name == "server") | (.env // [])[] | select(.name == "RUUM_APPS_DOMAIN") | .value // empty' <<<"$server")"
rest="${HOST%".$domain"}"
app="${rest%%.*}" tenant="${rest#*.}"
if [[ -z "$domain" || "$HOST" != *".$domain" || ! "$app" =~ $SLUG_RE || ! "$tenant" =~ $SLUG_RE ]]; then
  fail "RUUM_JOBS_HOST '$HOST' is not <app>.<space>.${domain:-<apps domain>}"; finish
fi
# The app of the host, as the gateway routes it (only validated slugs go into SQL).
if ! ids="$(sql "select tenant_id || ' ' || app_id from ruum_app_host_lookup('$tenant', '$app')")"; then
  unread "could not ask the platform database for the app of $HOST: $(kread_err)"; finish
fi
[[ "$ids" =~ ^$UUID_RE\ $UUID_RE$ ]] || { fail "the platform database names no live app for $HOST"; finish; }
T="${ids% *}" A="${ids#* }"
# app_runs: puts the runs the app got into $runs, one ID per line for each time, and the ID of its
# process into $boot (its list is gone when it changes). Exit 1 without the test app's answer.
runs="" boot=""
jobs_page() { jq -e '.app == "ruum-node22-job"' <<<"$APP_BODY" >/dev/null 2>&1; }
app_runs() {
  app_call 40 "https://$HOST/jobs"
  jobs_page || return 1
  runs="$(jq -r '.runs[].run' <<<"$APP_BODY")" boot="$(jq -r '.boot' <<<"$APP_BODY")"
}
# The first call may wake the app, and may find no place in its space (card OPS-12, ops/app-call.sh).
jobs_answer() { if jobs_page; then echo ok; else app_state "$APP_CODE" "$APP_BODY"; fi; }
app_rc=0
app_ask 40 "https://$HOST/jobs" jobs_answer || app_rc=$?
if [[ $app_rc == 3 ]]; then
  printf 'BLOCKED jobs: the test app at %s did not start: %s, also after %s s (no place for a test app, not a check result)\n' "$HOST" "$APP_BUSY_WHY" "$APP_BUSY_WAIT"
  busy=1; finish
elif [[ $app_rc != 0 ]] || ! app_runs; then
  fail "https://$HOST/jobs does not answer as testapps/node22-job (HTTP $APP_CODE)"; finish
fi
# With a made-up Ruum-User of the app itself: the gateway takes it off (it removes every incoming
# Ruum-* header) and sends its own token of the visitor, which the app refuses. The test app does
# not check signatures, so a 200 here means that such a header reached it.
b64url() { base64 | tr '+/' '-_' | tr -d '=\n'; }
forged="$(printf '{"alg":"EdDSA"}' | b64url).$(printf '{"actor":"app","env":"live","sub":"app:%s","aud":"app:%s"}' "$A" "$A" | b64url).eA"
code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 40 -X POST -H "Ruum-User: $forged" "https://$HOST/jobs/tick" 2>/dev/null || true)"
[[ "$code" == 403 ]] && pass "a request from outside to the path of the job, with a made-up Ruum-User, is refused by the app (403)" ||
  fail "a request from outside to the path of the job answered ${code:-nothing}, want the app's 403"

# stopped_apps: all stopped apps with jobs of the same space (the plan bounds its apps): "<app> <suspended|trashed>".
stopped_apps() {
  sql "select a.node_id || case when n.trashed_at is not null then ' trashed' else ' suspended' end $LIVE_JOBS and a.tenant_id = '$T' and (n.trashed_at is not null or t.state = 'suspended') order by 1"
}
if ! stopped="$(stopped_apps)"; then
  unread "could not list the stopped apps of the test space: $(kread_err)"; finish
fi

# next_due: seconds since 1970 of the job's next due time, and the database's now.
next_due() {
  sql "select extract(epoch from next_due)::bigint || ' ' || extract(epoch from now())::bigint from app_jobs where tenant_id = '$T' and app_node_id = '$A' and job = 'tick'"
}
# read_log: adds the start lines in the logs of all runtime API pods to $rtlog, each line once (it has
# its time). The check reads them at every poll, so a line that rotates away later still counts.
rtlog=""
read_log() {
  local log
  log="$(kread kubectl -n ruum logs -l app=ruum-runtime-api --since=15m --tail=-1 --prefix=false)" || return 1
  rtlog="$({ printf '%s\n' "$rtlog"; grep -F 'a job run starts' <<<"$log"; } | grep . | sort -u || true)"
}
# starts APP FILTER: the IDs of the runs in $rtlog that the runtime API pods sent to APP, one line for
# each time, whose due time passes the jq FILTER (. is the due time, $due the watched one). Runs
# that have ended count too.
starts() {
  jq -Rr --arg app "$1" --argjson due "$due" "fromjson? | select(type == \"object\") | .fields // {}
    | select(.message == \"a job run starts\" and .app == \$app and ((.due // 0) | $2)) | .run" <<<"$rtlog"
}
# The due time to watch: the next one.
due="" end=$(($(date +%s) + DUE_WAIT))
while [[ -z "$due" && $(date +%s) -lt $end ]]; do
  if ! row="$(next_due)"; then unread "could not read the queue of jobs: $(kread_err)"; finish; fi
  if [[ "$row" =~ ^([0-9]+)\ ([0-9]+)$ ]] && ((BASH_REMATCH[1] > BASH_REMATCH[2])); then
    due="${BASH_REMATCH[1]}" offset=$((BASH_REMATCH[2] - $(date +%s)))
  else
    sleep "$POLL"
  fi
done
[[ -n "$due" ]] || { fail "the queue has no next due time of the job tick of $HOST (is the app live with its job?)"; finish; }
# instances: the ready pods of the runtime API and how often each container restarted, one line each.
# The logs hold the starts, and two schedulers ran, only while these stay the same.
instances() {
  local json
  json="$(kread --nonempty kubectl -n ruum get pods -l app=ruum-runtime-api -o json)" || return 1
  jq -r '[.items[] | select(.metadata.deletionTimestamp == null and any(.status.conditions[]?; .type == "Ready" and .status == "True"))
    | .metadata.uid + " " + ([.status.containerStatuses[]?.restartCount] | map(tostring) | join(","))] | sort | .[]' <<<"$json"
}
if ! pods_before="$(instances)"; then unread "could not list the runtime API's pods: $(kread_err)"; finish; fi
ready="$(grep -c . <<<"$pods_before" || true)"
if [[ "$ready" -lt 2 ]]; then
  fail "$ready runtime API pods are ready: two are needed to prove that a due time goes to one of them"; finish
fi
pass "$ready runtime API pods are ready, each with the scheduler"
# Until WATCH after the due time, also when the run came at once: a second replica could still be
# waking the app. And at least AGAIN_WAIT after the app got the run (the scheduler logs the start
# before it connects). The app is asked all the time, so its sandbox stays the same one and keeps its
# list.
end=$((due - offset + WATCH)) again=0 boot_before="$boot" runs_before="$runs"
while :; do
  app_runs || true
  at="$(date +%s)"
  read_log || true
  if [[ $again == 0 ]] && ((at >= due - offset)) && first="$(starts "$A" '. == $due' | head -n 1)" &&
    [[ -n "$first" ]] && grep -qxF -- "$first" <<<"$runs"; then
    again=$(($(date +%s) + AGAIN_WAIT))
  fi
  ((at < end || at < again)) || break
  sleep "$POLL"
done
# One last read of the app and then of the logs for everything below (in this order: a run is logged
# before it reaches the app), and only then the look at the pods: the logs are
# complete only when the pods are the same.
if ! app_runs; then fail "https://$HOST/jobs stopped answering"; finish; fi
if ! read_log; then unread "could not read the runtime API's log: $(kread_err)"; finish; fi
if ! pods_after="$(instances)"; then unread "could not list the runtime API's pods: $(kread_err)"; finish; fi
if [[ "$pods_before" != "$pods_after" ]]; then
  unread "a runtime API pod was replaced or restarted while the check watched the due time $due, so the logs do not hold every start: run it again"; finish
fi
if [[ "$boot" != "$boot_before" ]]; then
  unread "the test app restarted while the check watched the due time $due, so its list of runs is not complete: run it again"; finish
fi
# A run that the app got in this time and no log names: a part of the logs is gone (rotated).
unknown="$(grep -vxF -f <(printf '%s\n' "${runs_before:-none}"; starts "$A" true) <<<"$runs" | grep -c . || true)"
if [[ "$unknown" != 0 ]]; then
  unread "the app got $unknown runs that the runtime API's logs do not name, so the logs are not complete: run it again"; finish
fi
sent="$(starts "$A" '. == $due')"
n="$(grep -c . <<<"$sent" || true)"
if [[ "$n" != 1 ]]; then
  fail "the due time $due (seconds since 1970) of the job started $n runs in all runtime API pods together, want 1"
elif [[ ! "$sent" =~ ^$UUID_RE$ ]]; then
  fail "the run of the due time $due has no run ID"
else
  pass "the due time $due (seconds since 1970) of the job started one run, in one runtime API pod"
  got="$(grep -cxF -- "$sent" <<<"$runs" || true)"
  [[ "$got" == 1 ]] && pass "the app got this run once" ||
    fail "the app got the run of the due time $due $got times in the $WATCH seconds after it, want once (an app that refuses its own job: a sandbox that a release before card APP-ENV started has no RUUM_AUDIENCE; README \"Scheduled jobs on staging\")"
fi
if ! row="$(next_due)"; then
  unread "could not read the queue of jobs: $(kread_err)"
elif [[ "$row" =~ ^([0-9]+)\ [0-9]+$ ]] && ((BASH_REMATCH[1] > due)); then
  pass "the queue went on to the next due time"
else
  fail "the queue did not go on after the due time $due"
fi

# 4. The stopped apps of the space. They have the same schedule (every 5 minutes), so this due time was
# theirs too: no run of it, also none that has ended, and no new sandbox. When an app
# was stopped or started again meanwhile, this says nothing.
if ! stopped_after="$(stopped_apps)"; then
  unread "could not list the stopped apps of the test space: $(kread_err)"; finish
fi
if [[ "$stopped" != "$stopped_after" ]]; then
  unread "an app with a job in the space of $HOST was stopped or started again while the check watched the due time $due: run it again"; finish
fi
for kind in suspended trashed; do
  apps="$(awk -v k="$kind" '$2 == k { print $1 }' <<<"$stopped")"
  if [[ -z "$apps" ]]; then
    skip "no $kind app with a job in the space of $HOST: not tested (README \"Scheduled jobs on staging\")"
    continue
  fi
  bad=0 count=0
  while read -r id; do
    [[ "$id" =~ ^$UUID_RE$ ]] || continue
    count=$((count + 1))
    if ! left="$(kread kubectl -n ruum-apps get pods -l "ruum.managed=ruum-runtime,ruum.tenant=$T,ruum.app=$id,ruum.env=live" -o json)"; then
      unread "could not look at the $kind app $id: $(kread_err)"; bad=1; continue
    fi
    ran="$(starts "$id" '. >= $due' | grep -c . || true)"
    pods="$(jq -r --argjson due "$due" '[.items[] | select((.metadata.creationTimestamp | fromdateiso8601) >= $due)] | length' <<<"$left" 2>/dev/null)"
    [[ "$ran" == 0 && "$pods" == 0 ]] || { fail "the $kind app $id got a run: $ran started runs, ${pods:-unknown} new sandbox pods"; bad=1; }
  done <<<"$apps"
  [[ $bad == 1 ]] || pass "$count $kind app(s) with a job got no run and no sandbox"
done
finish
