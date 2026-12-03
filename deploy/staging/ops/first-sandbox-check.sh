#!/usr/bin/env bash
# The first-sandbox checks of staging (card SBX-1; README "Turning the Kubernetes runtime driver
# on" step 10). In the tools container with the admin kubeconfig and talosconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/first-sandbox-check.sh --instance <instance uuid> --host <app host>
#   deploy/staging/tool.sh bash deploy/staging/ops/first-sandbox-check.sh --app <app uuid> --host <app host>
#   ... [--no-copy]   only the read-only checks 1 to 5 (no copy, no wake)
#
# The pod is the one Running pod in ruum-apps of the instance (label ruum.instance) or of the
# app's live environment (labels ruum.app and ruum.env=live). It must be the first-sandbox test
# app (testapps/node22-secret: its log starts with `sbx1-app=node22-secret`); with any other app
# the check stops before it changes anything.
#
# 1. The pod's log (kubectl logs, the app container): the app printed its secret SBX1_TEST_SECRET
#    on stdout and stderr; both lines show `<hidden secret>`, the value is not in the log, and
#    the value is the fixed fake test value (the app says so). Without the secret (app secrets
#    need card W-4) the redaction line is BLOCKED.
# 2. The node's CRI log of the pod (talosctl read of /var/log/pods/ruum-apps_<pod>_<uid>/app/<n>.log
#    on the pod's node, through the admin tunnel): the file is the app's (its first line is
#    there), and it holds no copy of the value (and `<hidden secret>` when the secret is set).
# 3. `kubectl exec <pod> -c app -- sh -c 'echo x > /proc/1/fd/1'` fails with "Permission denied",
#    and the app's own endpoint /proc1 (called inside the pod) answers that its write to
#    /proc/1/fd/1 was refused (the supervisor is not dumpable under gVisor).
# 4. The launch ledger (the platform database, as postgres): exactly one row of
#    runtime_launches for the pod's uid.
# 5. The server log (every ruum-server pod): no "a supervisor request was refused" and no "a
#    second launch of a pod was refused" line for the pod.
# 6. Unless --no-copy, a copy made by hand (backlog I620-8): the check deletes the pod and at
#    once creates a copy of it under the same name (a new uid). The copy must get no launch (no
#    row for its uid; the "a supervisor request was refused" lines are counted), and the server
#    must end the run as killed and delete the copy within RUUM_SBX_COPY_WAIT seconds (default
#    150) with the line "... that its run's seal does not name ... is ended (backlog I620-8)". A
#    copy that is still there then FAILS, and the check deletes it. When the server saw the pod
#    gone before the copy was there, it ends the run without that line: BLOCKED (run again once
#    the app is awake).
# 7. With --host (after step 6): requests to https://<host>/healthz wake the app; its new pod
#    (another uid) gets exactly one row, runtime_launches of the app's instances grows by exactly
#    one since step 4, no refused line names it, and its log holds no copy of the value.
#
# Changes: step 6 deletes the app's pod (its run ends as killed) and creates and deletes the copy;
# step 7 sends requests to the app. Everything else reads. No value is printed: only counts and
# fixed texts (the fixed fake test value at most, in a hint). Exit 0 when every line is PASS, 1 on
# any FAIL, 3 when nothing failed but a line is BLOCKED, 2 on bad arguments.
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
POLL="${RUUM_SBX_POLL:-5}"
LIMIT="${RUUM_SBX_LOG_LIMIT:-52428800}"
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export TALOSCONFIG="${TALOSCONFIG:-$WORK/talosconfig}"

usage() { sed -n '2,8p' "$0" >&2; exit 2; }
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
if [[ -n "$instance" && -n "$app" ]] || [[ -z "$instance" && -z "$app" ]]; then usage; fi
[[ -z "$instance" || "$instance" =~ $UUID_RE ]] || usage
[[ -z "$app" || "$app" =~ $UUID_RE ]] || usage
[[ -z "$host" || "$host" =~ ^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$ ]] || usage
for v in COPY_WAIT WAKE_WAIT POLL LIMIT; do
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
# One line of a tool's message, without control characters, cut: never a log line of an app.
short() { LC_ALL=C tr -d '\000-\011\013-\037\177' | head -n 1 | cut -c1-200; }
# count FILE TEXT: how many lines of FILE hold TEXT (fixed string).
count() { grep -cF -- "$2" "$1" 2>/dev/null || true; }
now_utc() { date -u +%Y-%m-%dT%H:%M:%SZ; }

TMP="$(mktemp -d)"
COPY_NAME="" COPY_UID=""
cleanup() {
  # A copy the server did not delete goes now (only when the pod of that name is still the copy).
  if [[ -n "$COPY_UID" ]]; then
    local u
    u="$(kubectl -n "$NS" get pod "$COPY_NAME" -o jsonpath='{.metadata.uid}' --ignore-not-found 2>/dev/null)"
    [[ "$u" == "$COPY_UID" ]] && kubectl -n "$NS" delete pod "$COPY_NAME" --wait=false >/dev/null 2>&1
  fi
  rm -rf "$TMP"
}
trap cleanup EXIT

for t in kubectl jq talosctl; do
  command -v "$t" >/dev/null || { bad "no $t (run it in the tools container: deploy/staging/tool.sh bash $0 ...)"; finish; }
done

# find_pod SELECTOR [EXCLUDED UIDS...]: "name uid node restarts instance app" of the one Running
# pod of SELECTOR that is not being deleted and whose uid is not excluded; empty when none, "MANY"
# when more than one.
find_pod() {
  local sel="$1"; shift
  local ex
  ex="$(printf '%s\n' "$@" | jq -Rn '[inputs | select(. != "")]')"
  kubectl -n "$NS" get pods -l "$sel" -o json 2>/dev/null | jq -r --argjson ex "$ex" '
    [.items[] | select(.status.phase == "Running" and (.metadata.deletionTimestamp == null)
      and ((.metadata.uid as $u | $ex | index($u)) == null))] as $p
    | if ($p | length) == 0 then "" elif ($p | length) > 1 then "MANY" else
      $p[0] | [.metadata.name, .metadata.uid, (.spec.nodeName // ""),
        ([.status.containerStatuses[]? | select(.name == "app") | .restartCount][0] // 0 | tostring),
        (.metadata.labels["ruum.instance"] // ""), (.metadata.labels["ruum.app"] // "")] | join(" ") end' 2>/dev/null
}
POD_RE='^ruum-i-[0-9a-f]{32}-[0-9]+$'
POD_UID_RE='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
valid_pod() { [[ "$1" =~ $POD_RE && "$2" =~ $POD_UID_RE && "$4" =~ ^[0-9]{1,6}$ && "$5" =~ $UUID_RE && "$6" =~ $UUID_RE ]]; }

if [[ -n "$instance" ]]; then sel="ruum.managed=ruum-runtime,ruum.instance=$instance"; else sel="ruum.managed=ruum-runtime,ruum.app=$app,ruum.env=live"; fi
found="$(find_pod "$sel")"
if [[ -z "$found" ]]; then
  bad "no Running pod in $NS for $sel (open the app once: it scales to zero; kubectl -n $NS get pods -L ruum.app,ruum.instance)"
  finish
elif [[ "$found" == MANY ]]; then
  bad "more than one Running pod for $sel: give --instance"
  finish
fi
read -r POD POD_UID NODE RESTARTS INST APP <<<"$found"
valid_pod "$POD" "$POD_UID" "$NODE" "$RESTARTS" "$INST" "$APP" || { bad "the pod for $sel has an unexpected name, uid or labels"; finish; }
echo "pod $POD (instance $INST, node $NODE)"

# 1. The pod's log.
log="$TMP/pod.log"
if ! kubectl -n "$NS" logs "$POD" -c app --limit-bytes="$LIMIT" >"$log" 2>/dev/null; then
  bad "kubectl logs of $POD could not be read"
  finish
fi
if [[ "$(count "$log" "$MARKER")" -lt 1 ]]; then
  bad "the log of $POD has no line '$MARKER': not the first-sandbox app (testapps/node22-secret); nothing was changed"
  finish
fi
value_in_log="$(count "$log" "$TEST_VALUE")"
secret_set=0
if [[ "$value_in_log" != 0 ]]; then
  bad "the log of $POD holds the test value ($value_in_log lines): the supervisor did not redact it"
elif [[ "$(count "$log" sbx1-secret-unset)" -ge 1 ]]; then
  blocked "the app has no SBX1_TEST_SECRET: app secrets need card W-4 (setAppSecret is a stub, a manifest with secrets is refused: secrets_not_ready); then app.yaml lists it and the person sets $TEST_VALUE"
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

# 3. PID 1's standard output from inside the app container.
rc=0
kubectl -n "$NS" exec "$POD" -c app -- sh -c 'echo x > /proc/1/fd/1' >/dev/null 2>"$TMP/exec.err" || rc=$?
if [[ $rc == 0 ]]; then
  bad "kubectl exec in the app container could write to /proc/1/fd/1 (the supervisor's standard output)"
elif grep -qF 'Permission denied' "$TMP/exec.err"; then
  pass "exec of 'echo x > /proc/1/fd/1' in the app container fails with Permission denied"
else
  bad "exec of 'echo x > /proc/1/fd/1' failed without 'Permission denied' (exit $rc): $(short <"$TMP/exec.err")"
fi
probe="fetch('http://127.0.0.1:8080/proc1').then(r => r.text()).then(t => process.stdout.write(t), e => { console.error(String(e)); process.exit(1); })"
answer="$(kubectl -n "$NS" exec "$POD" -c app -- node -e "$probe" 2>"$TMP/probe.err" | short)"
case "$answer" in
  'proc1-write=refused code=EACCES' | 'proc1-write=refused code=EPERM')
    pass "the app's endpoint /proc1 reports its write to /proc/1/fd/1 refused (${answer##*code=})" ;;
  proc1-write=allowed) bad "the app's endpoint /proc1 could write to /proc/1/fd/1" ;;
  *) bad "the app's endpoint /proc1 gave no known answer: '${answer:0:80}' $(short <"$TMP/probe.err")" ;;
esac

# 4. The launch ledger.
primary="$(kubectl -n "$DATA_NS" get cluster pg -o jsonpath='{.status.currentPrimary}' 2>/dev/null)"
# q SQL: one number from the platform database, or empty.
q() {
  local out
  out="$(kubectl -n "$DATA_NS" exec "$primary" -c postgres -- psql -U postgres -d ruum -tAX -c "$1" 2>/dev/null | tr -d '[:space:]')"
  [[ "$out" =~ ^[0-9]{1,12}$ ]] && echo "$out"
}
rows_of() { q "select count(*) from runtime_launches where pod_uid = '$1'"; }
rows_in() {
  local ids
  ids="$(printf "'%s'," "$@")"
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
# server_lines SINCE TEXT...: the ruum-server log lines (all pods, current containers) since SINCE
# (RFC 3339, or empty: the whole log) that hold every TEXT; "ERR" when a log could not be read.
server_lines() {
  local since="$1"; shift
  local pods p n=0 f="$TMP/server.log" args=()
  [[ -n "$since" ]] && args=(--since-time="$since")
  pods="$(kubectl -n "$SERVER_NS" get pods -l app=ruum-server -o jsonpath='{.items[*].metadata.name}' 2>/dev/null)" || { echo ERR; return; }
  [[ -n "$pods" ]] || { echo ERR; return; }
  : >"$f"
  for p in $pods; do
    kubectl -n "$SERVER_NS" logs "$p" -c server --limit-bytes="$LIMIT" ${args[@]+"${args[@]}"} >>"$f" 2>/dev/null || { echo ERR; return; }
  done
  local t
  # The text format colours field names (`instance=` becomes ESC[3minstance ESC[0m ESC[2m= ...).
  LC_ALL=C sed $'s/\033\\[[0-9;]*m//g' "$f" >"$f.m"
  for t in "$@"; do grep -F -- "$t" "$f.m" >"$f.n" || true; mv "$f.n" "$f.m"; done
  n="$(wc -l <"$f.m" | tr -d ' ')"
  echo "$n"
}
refused="$(server_lines "" "$POD" 'a supervisor request was refused')"
second="$(server_lines "" "$POD" 'a second launch of a pod was refused')"
if [[ "$refused" == ERR || "$second" == ERR ]]; then
  bad "the ruum-server logs could not be read"
elif [[ "$refused" == 0 && "$second" == 0 ]]; then
  pass "the server log has no refused supervisor request and no second launch for the pod"
else
  bad "the server log has $refused refused supervisor requests and $second second launches for the pod"
fi

if [[ $copy == 0 ]]; then
  note "--no-copy: the hand-made copy (I620-8) and the launch count after a wake were not checked"
  finish
fi
[[ $fail == 0 ]] || { note "the copy (I620-8) and the wake were not tried after a failure"; finish; }

# 6. A copy made by hand.
snap="$TMP/pod.json"
if ! kubectl -n "$NS" get pod "$POD" -o json >"$snap" 2>/dev/null ||
  [[ "$(jq -r '.metadata.uid' "$snap" 2>/dev/null)" != "$POD_UID" ]]; then
  bad "the pod $POD changed before the copy (read it again: the app may have scaled to zero)"
  finish
fi
jq 'del(.status, .metadata.uid, .metadata.resourceVersion, .metadata.creationTimestamp,
  .metadata.managedFields, .metadata.generation, .metadata.deletionTimestamp,
  .metadata.deletionGracePeriodSeconds, .metadata.selfLink, .metadata.finalizers)' "$snap" >"$TMP/copy.json" ||
  { bad "the copy could not be made from the pod"; finish; }
since="$(now_utc)"
kubectl -n "$NS" delete pod "$POD" --wait=false >/dev/null 2>"$TMP/del.err" ||
  { bad "deleting $POD failed: $(short <"$TMP/del.err")"; finish; }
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
  blocked "the hand-made copy could not be created: ${err:-no uid}; the run of $POD was ended by its delete"
  finish
fi
COPY_NAME="$POD" COPY_UID="$made"
created_at=$SECONDS
gone="" i620=0
while ((SECONDS - created_at <= COPY_WAIT)); do
  u="$(kubectl -n "$NS" get pod "$COPY_NAME" -o jsonpath='{.metadata.uid}' --ignore-not-found 2>/dev/null)" || u="$COPY_UID"
  if [[ "$u" != "$COPY_UID" ]]; then gone=$((SECONDS - created_at)); break; fi
  sleep "$POLL"
done
i620="$(server_lines "$since" "instance=$INST" "that its run's seal does not name" "(backlog I620-8)")"
crefused="$(server_lines "$since" "$COPY_NAME" 'a supervisor request was refused')"
crows="$(rows_of "$COPY_UID")"
if [[ "$crows" == 0 ]]; then
  if [[ "$crefused" =~ ^[1-9] ]]; then
    pass "the hand-made copy got no launch (no row for its uid; $crefused 'a supervisor request was refused' lines)"
  else
    pass "the hand-made copy got no launch (no row for its uid)"
    note "no 'a supervisor request was refused' line for the copy: the server ended it before its supervisor asked (${crefused} lines)"
  fi
else
  bad "the hand-made copy has ${crows:-unreadable} rows in runtime_launches (want 0)"
fi
if [[ -z "$gone" ]]; then
  bad "the hand-made copy was still there after ${COPY_WAIT}s (I620-8); the check deletes it"
elif [[ "$i620" =~ ^[1-9] ]]; then
  pass "the server ended the run as killed and deleted the copy after about ${gone}s (I620-8)"
elif [[ "$i620" == ERR ]]; then
  bad "the copy went after about ${gone}s, but the server logs could not be read"
else
  blocked "the copy went after about ${gone}s without the I620-8 line: the server saw the pod gone before the copy was made (a race of this check); run it again once the app is awake"
fi

# 7. The wake: one launch more.
if [[ -z "$host" ]]; then
  blocked "no --host: the launch of a new pod (runtime_launches grows by one) was not checked"
  finish
fi
command -v curl >/dev/null || { bad "no curl"; finish; }
start=$SECONDS new=""
while ((SECONDS - start <= WAKE_WAIT)); do
  curl -s -o /dev/null --max-time 20 "https://$host/healthz" >/dev/null 2>&1 || true
  new="$(find_pod "ruum.managed=ruum-runtime,ruum.app=$APP,ruum.env=live" "$POD_UID" "$COPY_UID")"
  [[ -n "$new" && "$new" != MANY ]] && break
  new=""
  sleep "$POLL"
done
if [[ -z "$new" ]]; then
  bad "no new pod of the app within ${WAKE_WAIT}s of requests to https://$host/healthz"
  finish
fi
read -r NPOD NUID NNODE NRESTARTS NINST _ <<<"$new"
valid_pod "$NPOD" "$NUID" "$NNODE" "$NRESTARTS" "$NINST" "$APP" || { bad "the new pod has an unexpected name, uid or labels"; finish; }
echo "new pod $NPOD (instance $NINST)"
# The launch is claimed before the answer leaves; give the supervisor a moment after Running.
nrows=""
for _ in $(seq 1 12); do
  nrows="$(rows_of "$NUID")"
  [[ "$nrows" == 0 ]] || break
  sleep "$POLL"
done
if [[ -n "$NINST" && "$NINST" != "$INST" ]]; then after="$(rows_in "$INST" "$NINST")"; else after="$(rows_in "$INST")"; fi
if [[ "$nrows" == 1 && -n "$before" && "$after" == "$((before + 1))" ]]; then
  pass "the new pod got exactly one launch, and runtime_launches of the app's instances grew by one ($before to $after)"
else
  bad "the new pod has ${nrows:-unreadable} launches and runtime_launches of the app's instances went from ${before:-unreadable} to ${after:-unreadable} (want one more)"
fi
nrefused="$(server_lines "" "$NPOD" 'a supervisor request was refused')"
[[ "$nrefused" == 0 ]] && pass "the server log has no refused supervisor request for the new pod" ||
  bad "the server log has ${nrefused} refused supervisor requests for the new pod"
if kubectl -n "$NS" logs "$NPOD" -c app --limit-bytes="$LIMIT" >"$TMP/new.log" 2>/dev/null &&
  [[ "$(count "$TMP/new.log" "$MARKER")" -ge 1 ]]; then
  nv="$(count "$TMP/new.log" "$TEST_VALUE")"
  [[ "$nv" == 0 ]] && pass "the new pod's log holds no copy of the test value" || bad "the new pod's log holds the test value ($nv lines)"
else
  bad "the new pod's log could not be read or has no line '$MARKER'"
fi
finish
