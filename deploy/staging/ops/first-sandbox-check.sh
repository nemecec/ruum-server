#!/usr/bin/env bash
# The first-sandbox checks of staging (card SBX-1; README "Turning the Kubernetes runtime driver
# on" step 10). In the tools container with the admin kubeconfig and talosconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/first-sandbox-check.sh --app <app uuid> [--instance <uuid>] [--host <app host>] [--no-copy]
#
#   --app       the app ID of the test app (testapps/node22-secret) that the person deployed and
#               gave the orchestrator: the only trust anchor for which pod the check may change
#   --instance  optional: the instance must be this one
#   --host      the app's host: wake the app once after it scaled to zero (step 6)
#   --no-copy   no hand-made copy (step 7): the app keeps running
#
# The pod is the one Running pod in ruum-apps with the labels ruum.app=<app> and ruum.env=live,
# which the runtime driver writes (an app cannot write its pod); its name must be its instance's
# (ruum-i-<instance without dashes>-<run>). Its log must also start with `sbx1-app=node22-secret`
# (a guard against a wrong app ID, not a proof: the app writes its own log).
#
# 1. The pod's log (kubectl logs, the app container): the app printed its secret SBX1_TEST_SECRET
#    on stdout and stderr; both lines show `<hidden secret>`, the value is not in the log, and
#    the value is the fixed fake test value (the app says so). An app that started without the
#    secret (deployed from an app.yaml without `secrets: [SBX1_TEST_SECRET]`, or its value was
#    deleted after the publish) makes the redaction line BLOCKED: enter the value and publish
#    again (README step 10).
# 2. The node's CRI log of the pod (talosctl read of /var/log/pods/ruum-apps_<pod>_<uid>/app/<n>.log
#    on the pod's node, through the admin tunnel): the file is the app's (its first line is
#    there), and it holds no copy of the value (and `<hidden secret>` when the secret is set).
# 3. `kubectl exec <pod> -c app -- sh -c 'echo x > /proc/1/fd/1'` fails with the shell's
#    "/proc/1/fd/1: Permission denied", and the app's own endpoint /proc1 (called inside the pod)
#    answers that its write to /proc/1/fd/1 was refused (the supervisor is not dumpable under
#    gVisor). The answer is compared, never printed.
# 4. The launch ledger (the platform database, as postgres): exactly one row of
#    runtime_launches for the pod's uid.
# 5. The server log (every ruum-server pod, current and previous containers): no "a supervisor
#    request was refused" and no "a second launch of a pod was refused" line for the pod.
# 6. With --host: the check waits (up to RUUM_SBX_IDLE_WAIT seconds, default 1500; the node22 idle
#    timeout is 15 minutes; nobody may open the app meanwhile) until the app scaled to zero (no
#    pod left), then requests https://<host>/healthz until a new pod runs. The new pod gets
#    exactly one row, runtime_launches of the app's instances grows by exactly one since step 4,
#    no refused line names it, and its log holds no copy of the value. Steps 7 then uses it.
#    (Only a scaled-to-zero instance wakes on a request: one that exited answers "crashed".)
# 7. Unless --no-copy, a copy made by hand (backlog I620-8): the check deletes the pod (with its
#    uid as precondition) and at once creates a copy of it under the same name (a new uid). The
#    copy must get no launch (no row for its uid) and the server must refuse its supervisor's
#    request (a "a supervisor request was refused" line for the pod name since the copy); the
#    server must end the run as killed and delete the copy within RUUM_SBX_COPY_WAIT seconds
#    (default 150) with the line "... that its run's seal does not name ... is ended (backlog
#    I620-8)". A copy still there then FAILS, and the check deletes it (uid precondition). The
#    server writes its lines just before it deletes the copy, and the log read can lag behind:
#    the check reads the server logs again every RUUM_SBX_POLL seconds until both lines are there,
#    for at most RUUM_SBX_LINE_WAIT seconds (default 120) after the copy went (card OPS-3). Without
#    the I620-8 line after that bound the line FAILS (never BLOCKED for timing). One exception to
#    "a FAIL is a defect": this FAIL after a PASS of the refusal line can be the check's own race
#    (the server read the pod's status after the delete and before the copy existed, so it ended
#    the run as a gone pod, without the I620-8 line, and deleted the copy later). Then publish the
#    app again and run the check once more; a second such FAIL is a defect: stop and report it.
#    When the server ended the copy before its supervisor asked, the refusal line is BLOCKED:
#    publish the app again and run the check again.
#    After step 7 the app's run has ended as killed: the app answers "crashed" until the person
#    publishes it again (README step 10).
#
# A log read that reaches RUUM_SBX_LOG_LIMIT bytes (default 50 MiB) is incomplete: an absence
# claim on it FAILS. Changes: step 6 sends requests to the app; step 7 deletes the app's pod and
# creates and deletes the copy. Everything else reads. No value and no app output is printed:
# only counts and fixed texts (the fixed fake test value at most, in a hint). Exit 0 when every
# line is PASS, 1 on any FAIL, 3 when nothing failed but a line is BLOCKED, 2 on bad arguments.
# Exit 1 is a defect, with one exception: the I620-8 FAIL of step 7 once (see step 7).
set -uo pipefail
NS=ruum-apps
SERVER_NS=ruum
DATA_NS=data
# The fixed fake test value of testapps/node22-secret/server.js (not a secret).
TEST_VALUE=ruum-sbx1-fixed-test-value-0001
MARKER=sbx1-app=node22-secret
HIDDEN='<hidden secret>'
COPY_WAIT="${RUUM_SBX_COPY_WAIT:-150}"
WAKE_WAIT="${RUUM_SBX_WAKE_WAIT:-240}"
IDLE_WAIT="${RUUM_SBX_IDLE_WAIT:-1500}"
LINE_WAIT="${RUUM_SBX_LINE_WAIT:-120}"
POLL="${RUUM_SBX_POLL:-5}"
LIMIT="${RUUM_SBX_LOG_LIMIT:-52428800}"
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export TALOSCONFIG="${TALOSCONFIG:-$WORK/talosconfig}"

usage() { sed -n '2,13p' "$0" >&2; exit 2; }
UUID_RE='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
instance="" app="" host="" copy=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --instance) instance="${2:-}"; shift 2 || usage ;;
    --app) app="${2:-}"; shift 2 || usage ;;
    --host) host="${2:-}"; shift 2 || usage ;;
    --no-copy) copy=0; shift ;;
    *) usage ;;
  esac
done
[[ "$app" =~ $UUID_RE ]] || usage
[[ -z "$instance" || "$instance" =~ $UUID_RE ]] || usage
[[ -z "$host" || "$host" =~ ^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$ ]] || usage
for v in COPY_WAIT WAKE_WAIT IDLE_WAIT LINE_WAIT POLL LIMIT; do
  [[ "${!v}" =~ ^[0-9]{1,10}$ ]] || { echo "first-sandbox-check: RUUM_SBX_$v must be a number" >&2; exit 2; }
done

fail=0 blocked=0
pass() { printf 'PASS %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; fail=1; }
blocked() { printf 'BLOCKED %s\n' "$*"; blocked=1; }
note() { printf 'NOTE %s\n' "$*"; }
finish() {
  if [[ $fail == 1 ]]; then echo "first-sandbox check: FAILED"; exit 1; fi
  if [[ $blocked == 1 ]]; then echo "first-sandbox check: not complete (BLOCKED lines above)"; exit 3; fi
  echo "first-sandbox check: passed"
  exit 0
}
# One line of a tool's own message (kubectl, talosctl), without control characters, cut. Never
# used on app output.
short() { LC_ALL=C tr -d '\000-\011\013-\037\177' | head -n 1 | cut -c1-200; }
# count FILE TEXT: how many lines of FILE hold TEXT (fixed string).
count() { grep -cF -- "$2" "$1" 2>/dev/null || true; }
now_utc() { date -u +%Y-%m-%dT%H:%M:%SZ; }
size() { wc -c <"$1" | tr -d ' '; }

TMP="$(mktemp -d)"
COPY_NAME="" COPY_UID=""
# delete_uid NAME UID: deletes the pod NAME only while its uid is UID (a precondition of the API
# server, so a pod made again under that name in between stays).
delete_uid() {
  jq -n --arg u "$2" '{kind: "DeleteOptions", apiVersion: "v1", preconditions: {uid: $u}}' >"$TMP/delete-$2.json"
  kubectl delete --raw "/api/v1/namespaces/$NS/pods/$1" -f "$TMP/delete-$2.json" >/dev/null 2>"$TMP/del.err"
}
cleanup() {
  # A copy the server did not delete goes now.
  [[ -n "$COPY_UID" ]] && delete_uid "$COPY_NAME" "$COPY_UID"
  rm -rf "$TMP"
}
trap cleanup EXIT

for t in kubectl jq talosctl; do
  command -v "$t" >/dev/null || { bad "no $t (run it in the tools container: deploy/staging/tool.sh bash $0 ...)"; finish; }
done

# fetch_log OUT ARGS...: kubectl logs ARGS into OUT. 0 read, 1 not read, 2 cut at LIMIT (an
# absence claim on it would not hold).
fetch_log() {
  local out="$1"; shift
  kubectl logs "$@" --limit-bytes="$LIMIT" >"$out" 2>/dev/null || return 1
  [[ "$(size "$out")" -lt "$LIMIT" ]] || return 2
}

# find_pod [EXCLUDED UIDS...]: "name uid node restarts instance" of the one Running pod of the app
# (labels written by the driver) that is not being deleted and whose uid is not excluded; empty
# when none, "MANY" when more than one, "ERR" when the list could not be read.
SEL="ruum.managed=ruum-runtime,ruum.app=$app,ruum.env=live"
find_pod() {
  local ex json
  ex="$(printf '%s\n' "$@" | jq -Rn '[inputs | select(. != "")]')"
  json="$(kubectl -n "$NS" get pods -l "$SEL" -o json 2>/dev/null)" || { echo ERR; return; }
  jq -r --argjson ex "$ex" --arg app "$app" '
    [.items[] | select(.status.phase == "Running" and (.metadata.deletionTimestamp == null)
      and .metadata.labels["ruum.app"] == $app
      and ((.metadata.uid as $u | $ex | index($u)) == null))] as $p
    | if ($p | length) == 0 then "" elif ($p | length) > 1 then "MANY" else
      $p[0] | [.metadata.name, .metadata.uid, (.spec.nodeName // ""),
        ([.status.containerStatuses[]? | select(.name == "app") | .restartCount][0] // 0 | tostring),
        (.metadata.labels["ruum.instance"] // "")] | join(" ") end' <<<"$json" 2>/dev/null || echo ERR
}
# app_pods: how many pods of the app exist (any phase), or ERR.
app_pods() {
  local names
  names="$(kubectl -n "$NS" get pods -l "$SEL" -o name 2>/dev/null)" || { echo ERR; return; }
  grep -c . <<<"$names" || true
}
POD_UID_RE='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
# valid_pod NAME UID NODE RESTARTS INSTANCE: the name is the instance's pod name.
valid_pod() {
  local hex="${5//-/}"
  [[ "$5" =~ $UUID_RE && "$1" =~ ^ruum-i-${hex}-[0-9]{1,9}$ && "$2" =~ $POD_UID_RE && -n "$3" && "$4" =~ ^[0-9]{1,6}$ ]]
}

found="$(find_pod)"
case "$found" in
  "") bad "no Running pod in $NS for the app $app (open the app once: it scales to zero; kubectl -n $NS get pods -L ruum.app,ruum.instance)"; finish ;;
  MANY) bad "more than one Running pod for the app $app"; finish ;;
  ERR) bad "the pods of the app could not be listed"; finish ;;
esac
read -r POD POD_UID NODE RESTARTS INST <<<"$found"
valid_pod "$POD" "$POD_UID" "$NODE" "$RESTARTS" "$INST" || { bad "the pod of the app has an unexpected name, uid or labels"; finish; }
if [[ -n "$instance" && "$INST" != "$instance" ]]; then bad "the app's pod belongs to another instance than --instance"; finish; fi
echo "pod $POD (instance $INST, node $NODE)"

# 1. The pod's log.
log="$TMP/pod.log"
fetch_log "$log" -n "$NS" "$POD" -c app
case $? in
  1) bad "kubectl logs of $POD could not be read"; finish ;;
  2) bad "the log of $POD reached ${LIMIT} bytes: incomplete, no claim on it holds"; finish ;;
esac
if ! head -n 5 "$log" | grep -qxF -- "$MARKER"; then
  bad "the log of $POD does not start with '$MARKER': not the first-sandbox app (testapps/node22-secret); nothing was changed"
  finish
fi
value_in_log="$(count "$log" "$TEST_VALUE")"
secret_set=0
if [[ "$value_in_log" != 0 ]]; then
  bad "the log of $POD holds the test value ($value_in_log lines): the supervisor did not redact it"
elif [[ "$(count "$log" sbx1-secret-unset)" -ge 1 ]]; then
  blocked "the app started without SBX1_TEST_SECRET: deploy testapps/node22-secret (its app.yaml lists the secret), enter $TEST_VALUE in the app's settings (Secrets, preview off) and publish again (README step 10)"
else
  secret_set=1
  out_ok="$(count "$log" "sbx1-secret-out=$HIDDEN")" err_ok="$(count "$log" "sbx1-secret-err=$HIDDEN")"
  if [[ "$out_ok" -ge 1 && "$err_ok" -ge 1 ]]; then
    pass "kubectl logs of the pod show '$HIDDEN' for the secret on stdout and stderr, and no copy of its value"
  else
    bad "the log of $POD lacks 'sbx1-secret-out=$HIDDEN' or 'sbx1-secret-err=$HIDDEN' (stdout $out_ok, stderr $err_ok lines)"
  fi
  if [[ "$(count "$log" sbx1-secret-match=yes)" -ge 1 ]]; then
    pass "the app's secret holds the fixed fake test value"
  else
    bad "the app's secret is not the fixed fake test value: set SBX1_TEST_SECRET to $TEST_VALUE (never a real value)"
  fi
fi

# 2. The node's CRI log of the pod.
ip="$(kubectl get node "$NODE" -o jsonpath='{.status.addresses[?(@.type=="InternalIP")].address}' 2>/dev/null)"
cri="$TMP/cri.log"
cri_path="/var/log/pods/${NS}_${POD}_${POD_UID}/app/${RESTARTS}.log"
if [[ ! "$ip" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]]; then
  bad "the InternalIP of node $NODE could not be read"
elif ! talosctl -n "$ip" read "$cri_path" >"$cri" 2>"$TMP/talos.err"; then
  bad "talosctl read of the pod's CRI log on $NODE failed: $(short <"$TMP/talos.err")"
elif [[ "$(count "$cri" "$MARKER")" -lt 1 ]]; then
  bad "the CRI log $cri_path on $NODE holds no line of the app (wrong file, or it was rotated)"
else
  cri_value="$(count "$cri" "$TEST_VALUE")"
  if [[ "$cri_value" != 0 ]]; then
    bad "the node's CRI log of the pod holds the test value ($cri_value lines)"
  elif [[ $secret_set == 1 && "$(count "$cri" "$HIDDEN")" -lt 2 ]]; then
    bad "the node's CRI log of the pod holds no copy of the value but not both '$HIDDEN' lines either"
  else
    pass "the node's CRI log of the pod ($(wc -l <"$cri" | tr -d ' ') lines on $NODE) holds no copy of the test value"
  fi
fi

# 3. PID 1's standard output from inside the app container. The shell names the path it could
# not open: a failure before the redirection (no shell, an exec error) does not pass.
rc=0
kubectl -n "$NS" exec "$POD" -c app -- sh -c 'echo x > /proc/1/fd/1' >/dev/null 2>"$TMP/exec.err" || rc=$?
if [[ $rc == 0 ]]; then
  bad "kubectl exec in the app container could write to /proc/1/fd/1 (the supervisor's standard output)"
elif grep -qE '/proc/1/fd/1: (.*: )?Permission denied' "$TMP/exec.err"; then
  pass "exec of 'echo x > /proc/1/fd/1' in the app container fails with Permission denied"
else
  bad "exec of 'echo x > /proc/1/fd/1' failed without '/proc/1/fd/1: Permission denied' (exit $rc, $(size "$TMP/exec.err") bytes of messages)"
fi
probe="fetch('http://127.0.0.1:8080/proc1').then(r => r.text()).then(t => process.stdout.write(t), () => process.exit(1))"
prc=0
kubectl -n "$NS" exec "$POD" -c app -- node -e "$probe" >"$TMP/probe.out" 2>/dev/null || prc=$?
answer="$(head -c 200 "$TMP/probe.out" | tr -d '\r\n')"
case "$answer" in
  'proc1-write=refused code=EACCES' | 'proc1-write=refused code=EPERM')
    pass "the app's endpoint /proc1 reports its write to /proc/1/fd/1 refused (${answer##*code=})" ;;
  proc1-write=allowed) bad "the app's endpoint /proc1 could write to /proc/1/fd/1" ;;
  *) bad "the app's endpoint /proc1 gave no known answer (exit $prc, $(size "$TMP/probe.out") bytes; not printed)" ;;
esac

# 4. The launch ledger.
primary="$(kubectl -n "$DATA_NS" get cluster pg -o jsonpath='{.status.currentPrimary}' 2>/dev/null)"
# q SQL: one number from the platform database, or empty. Only validated UUIDs go into SQL.
q() {
  local out
  out="$(kubectl -n "$DATA_NS" exec "$primary" -c postgres -- psql -U postgres -d ruum -tAX -c "$1" 2>/dev/null | tr -d '[:space:]')"
  [[ "$out" =~ ^[0-9]{1,12}$ ]] && echo "$out"
}
rows_of() { [[ "$1" =~ $POD_UID_RE ]] && q "select count(*) from runtime_launches where pod_uid = '$1'"; }
rows_in() {
  local ids="" i
  for i in "$@"; do [[ "$i" =~ $UUID_RE ]] || return; ids+="'$i',"; done
  q "select count(*) from runtime_launches where instance_id in (${ids%,})"
}
before=""
if [[ ! "$primary" =~ ^pg-[0-9]+$ ]]; then
  bad "no primary of the CNPG cluster pg in $DATA_NS"
else
  n="$(rows_of "$POD_UID")"
  before="$(rows_in "$INST")"
  if [[ -z "$n" || -z "$before" ]]; then
    bad "runtime_launches could not be read"; before=""
  elif [[ "$n" == 1 ]]; then
    pass "runtime_launches holds exactly one launch of the pod ($before for the instance)"
  else
    bad "runtime_launches holds $n launches of the pod (want exactly 1)"
  fi
fi

# 5. The server log.
# server_lines SINCE TEXT...: how many ruum-server log lines (all pods; the current containers,
# and the previous one of a container that restarted) since SINCE (RFC 3339, or empty: the whole
# log) hold every TEXT. "ERR" when a log could not be read or reached the limit.
server_lines() {
  local since="$1"; shift
  local list p r f="$TMP/server.log" args=() t
  [[ -n "$since" ]] && args=(--since-time="$since")
  list="$(kubectl -n "$SERVER_NS" get pods -l app=ruum-server -o json 2>/dev/null |
    jq -r '.items[] | .metadata.name + " " + ([.status.containerStatuses[]? | select(.name == "server") | .restartCount][0] // 0 | tostring)' 2>/dev/null)" || { echo ERR; return; }
  [[ -n "$list" ]] || { echo ERR; return; }
  : >"$f"
  while read -r p r; do
    [[ "$p" =~ ^ruum-server-[a-z0-9-]+$ && "$r" =~ ^[0-9]+$ ]] || { echo ERR; return; }
    fetch_log "$f.one" -n "$SERVER_NS" "$p" -c server ${args[@]+"${args[@]}"} || { echo ERR; return; }
    cat "$f.one" >>"$f"
    if [[ "$r" != 0 ]]; then
      fetch_log "$f.one" -n "$SERVER_NS" "$p" -c server --previous ${args[@]+"${args[@]}"} || { echo ERR; return; }
      cat "$f.one" >>"$f"
    fi
  done <<<"$list"
  # The text format colours field names (`instance=` becomes ESC[3minstance ESC[0m ESC[2m= ...).
  LC_ALL=C sed $'s/\033\\[[0-9;]*m//g' "$f" >"$f.m"
  for t in "$@"; do grep -F -- "$t" "$f.m" >"$f.n" || true; mv "$f.n" "$f.m"; done
  wc -l <"$f.m" | tr -d ' '
}
# server_clean POD WHAT: the PASS or FAIL line of "no refused request and no second launch".
server_clean() {
  local refused second
  refused="$(server_lines "" "$1" 'a supervisor request was refused')"
  second="$(server_lines "" "$1" 'a second launch of a pod was refused')"
  if [[ "$refused" == ERR || "$second" == ERR ]]; then
    bad "the ruum-server logs could not be read whole"
  elif [[ "$refused" == 0 && "$second" == 0 ]]; then
    pass "the server log has no refused supervisor request and no second launch for $2"
  else
    bad "the server log has $refused refused supervisor requests and $second second launches for $2"
  fi
}
server_clean "$POD" "the pod"

# 6. The wake: one launch more.
if [[ -z "$host" ]]; then
  blocked "no --host: the launch of a new pod after a scale to zero (runtime_launches grows by one) was not checked"
elif [[ $fail == 1 ]]; then
  note "the wake was not tried after a failure"
elif ! command -v curl >/dev/null; then
  bad "no curl"
else
  echo "waiting until the app scales to zero (up to ${IDLE_WAIT}s; do not open it)"
  start=$SECONDS idle=""
  while ((SECONDS - start <= IDLE_WAIT)); do
    [[ "$(app_pods)" == 0 ]] && { idle=1; break; }
    sleep "$POLL"
  done
  new=""
  if [[ -z "$idle" ]]; then
    bad "the app did not scale to zero within ${IDLE_WAIT}s (somebody used it, or the idle timeout is longer)"
  else
    start=$SECONDS
    while ((SECONDS - start <= WAKE_WAIT)); do
      curl -s -o /dev/null --max-time 20 "https://$host/healthz" >/dev/null 2>&1 || true
      new="$(find_pod "$POD_UID")"
      [[ -n "$new" && "$new" != MANY && "$new" != ERR ]] && break
      new=""
      sleep "$POLL"
    done
    [[ -n "$new" ]] || bad "no new pod of the app within ${WAKE_WAIT}s of requests to https://$host/healthz"
  fi
  if [[ -n "$new" ]]; then
    read -r NPOD NUID NNODE NRESTARTS NINST <<<"$new"
    if ! valid_pod "$NPOD" "$NUID" "$NNODE" "$NRESTARTS" "$NINST"; then
      bad "the new pod has an unexpected name, uid or labels"
    else
      echo "new pod $NPOD (instance $NINST)"
      # The launch is claimed before the answer leaves; give the supervisor a moment after Running.
      nrows=""
      for _ in $(seq 1 12); do
        nrows="$(rows_of "$NUID")"
        [[ "$nrows" == 0 ]] || break
        sleep "$POLL"
      done
      if [[ "$NINST" != "$INST" ]]; then after="$(rows_in "$INST" "$NINST")"; else after="$(rows_in "$INST")"; fi
      if [[ "$nrows" == 1 && -n "$before" && "$after" == "$((before + 1))" ]]; then
        pass "the new pod got exactly one launch, and runtime_launches of the app's instances grew by one ($before to $after)"
      else
        bad "the new pod has ${nrows:-unreadable} launches and runtime_launches of the app's instances went from ${before:-unreadable} to ${after:-unreadable} (want one more)"
      fi
      server_clean "$NPOD" "the new pod"
      fetch_log "$TMP/new.log" -n "$NS" "$NPOD" -c app
      lrc=$?
      if [[ $lrc == 0 ]] && head -n 5 "$TMP/new.log" | grep -qxF -- "$MARKER"; then
        nv="$(count "$TMP/new.log" "$TEST_VALUE")"
        if [[ "$nv" != 0 ]]; then
          bad "the new pod's log holds the test value ($nv lines)"
        elif [[ $secret_set == 1 ]]; then
          # The woken pod got its secret through its own launch, and the supervisor hid it again
          # (Kimi review of W-4, finding 7): an unset secret is no PASS.
          if [[ "$(count "$TMP/new.log" sbx1-secret-unset)" -ge 1 ]]; then
            bad "the new pod started without SBX1_TEST_SECRET, while the first pod had it"
          elif [[ "$(count "$TMP/new.log" sbx1-secret-match=yes)" -ge 1 && "$(count "$TMP/new.log" "sbx1-secret-out=$HIDDEN")" -ge 1 && "$(count "$TMP/new.log" "sbx1-secret-err=$HIDDEN")" -ge 1 ]]; then
            pass "the new pod got the secret at its launch, and its log shows '$HIDDEN' for it and no copy of the test value"
          else
            bad "the new pod's log lacks 'sbx1-secret-match=yes' or a '$HIDDEN' line for the secret"
          fi
        else
          pass "the new pod's log holds no copy of the test value"
        fi
      else
        bad "the new pod's log could not be read whole or does not start with '$MARKER'"
      fi
      POD="$NPOD" POD_UID="$NUID" INST="$NINST"
    fi
  fi
fi

if [[ $copy == 0 ]]; then
  note "--no-copy: the hand-made copy (I620-8) was not checked"
  finish
fi
[[ $fail == 0 ]] || { note "the copy (I620-8) was not tried after a failure"; finish; }

# 7. A copy made by hand.
snap="$TMP/pod.json"
if ! kubectl -n "$NS" get pod "$POD" -o json >"$snap" 2>/dev/null ||
  [[ "$(jq -r '.metadata.uid' "$snap" 2>/dev/null)" != "$POD_UID" ]] ||
  [[ "$(jq -r '.metadata.labels["ruum.app"]' "$snap" 2>/dev/null)" != "$app" ]]; then
  bad "the pod $POD changed before the copy (run the check again: the app may have scaled to zero)"
  finish
fi
jq 'del(.status, .metadata.uid, .metadata.resourceVersion, .metadata.creationTimestamp,
  .metadata.managedFields, .metadata.generation, .metadata.deletionTimestamp,
  .metadata.deletionGracePeriodSeconds, .metadata.selfLink, .metadata.finalizers)' "$snap" >"$TMP/copy.json" ||
  { bad "the copy could not be made from the pod"; finish; }
since="$(now_utc)"
delete_uid "$POD" "$POD_UID" || { bad "deleting $POD failed: $(short <"$TMP/del.err")"; finish; }
made="" err=""
for _ in $(seq 1 600); do
  if made="$(kubectl -n "$NS" create -f "$TMP/copy.json" -o jsonpath='{.metadata.uid}' 2>"$TMP/create.err")"; then
    break
  fi
  made=""
  err="$(short <"$TMP/create.err")"
  # The name is free once the pod is gone; any other refusal ends the step.
  [[ "$err" == *AlreadyExists* || "$err" == *"already exists"* || "$err" == *"being deleted"* ]] || break
  sleep 0.2
done
if [[ ! "$made" =~ $POD_UID_RE ]]; then
  # The answer may have been lost after the API server made the copy: a pod of that name with
  # another uid and the app's label is adopted, so it is checked and cleaned up.
  read -r u l < <(kubectl -n "$NS" get pod "$POD" -o json 2>/dev/null | jq -r '(.metadata.uid // "") + " " + (.metadata.labels["ruum.app"] // "")' 2>/dev/null)
  if [[ "${u:-}" =~ $POD_UID_RE && "$u" != "$POD_UID" && "${l:-}" == "$app" ]]; then
    made="$u"
    note "the create gave no answer, but a copy exists: it is checked"
  else
    blocked "the hand-made copy could not be created: ${err:-no uid}; the run of $POD was ended by its delete"
    finish
  fi
fi
COPY_NAME="$POD" COPY_UID="$made"
created_at=$SECONDS
gone=""
while ((SECONDS - created_at <= COPY_WAIT)); do
  u="$(kubectl -n "$NS" get pod "$COPY_NAME" -o jsonpath='{.metadata.uid}' --ignore-not-found 2>/dev/null)" || u="$COPY_UID"
  if [[ "$u" != "$COPY_UID" ]]; then gone=$((SECONDS - created_at)); break; fi
  sleep "$POLL"
done
# The server's lines about the copy, read again until both are there or LINE_WAIT seconds after
# the copy went (the log read can lag behind the delete; card OPS-3). A read error ends the wait.
# A copy that stayed is a FAIL already: one read.
line_start=$SECONDS
while :; do
  i620="$(server_lines "$since" "instance=$INST" "that its run's seal does not name" "(backlog I620-8)")"
  crefused="$(server_lines "$since" "$COPY_NAME" 'a supervisor request was refused')"
  [[ "$i620" != ERR && "$crefused" != ERR ]] || break
  [[ -n "$gone" && ( "$i620" == 0 || "$crefused" == 0 ) ]] || break
  ((SECONDS - line_start < LINE_WAIT)) || break
  sleep "$POLL"
done
crows="$(rows_of "$COPY_UID")"
if [[ "$crows" == 0 ]]; then
  pass "the hand-made copy got no launch (no row in runtime_launches for its uid)"
else
  bad "the hand-made copy has ${crows:-unreadable} rows in runtime_launches (want 0)"
fi
case "$crefused" in
  ERR) bad "the server logs since the copy could not be read whole" ;;
  0) blocked "no 'a supervisor request was refused' line for the copy: the server ended it before its supervisor asked, so the refusal was not seen; publish the app again and run the check again" ;;
  *) pass "the server refused the copy's supervisor request ($crefused lines)" ;;
esac
if [[ -z "$gone" ]]; then
  bad "the hand-made copy was still there after ${COPY_WAIT}s (I620-8); the check deletes it"
elif [[ "$i620" == ERR ]]; then
  bad "the copy went after about ${gone}s, but the server logs could not be read whole"
elif [[ "$i620" != 0 ]]; then
  pass "the server ended the run as killed and deleted the copy after about ${gone}s (I620-8)"
else
  bad "the copy went after about ${gone}s, but no server log line said that its run's seal does not name it (I620-8) within ${LINE_WAIT}s: the server did not end it as a copy, or (the check's own race) it saw the pod gone before the copy was made; publish the app again and run the check once more, and a second such FAIL is a defect: stop and report it"
fi
note "the app's run ended as killed: it answers 'crashed' until the person publishes it again"
finish
