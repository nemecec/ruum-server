#!/usr/bin/env bash
# Tests of ops/error-log-check.sh (card ERR-1), offline: the kinds of ERROR lines carry no value,
# the counts and the threshold, and the pods and logs come from a fake kubectl; every read
# failure fails the check. Needs jq. Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/error-log-check.sh"
FIX="$HERE/fixtures/error-log"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export RUUM_STAGING_ERRORS_TEMPLATES="$FIX/templates.txt" RUUM_STAGING_ERRORS_TOP=10
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
has() { [[ "$1" == *"$2"* ]] && ok "error-log: $3" || bad "error-log: $3: $1"; }
lacks() { [[ "$1" != *"$2"* ]] || bad "error-log: '$2' reached the report: $1"; }

out="$(bash "$CHECK" --summarize ruum-server <"$FIX/server.txt")"
has "$out" "ruum-server: 10 ERROR lines" "counts the ERROR lines of the text format (not INFO, not WARN: a 504 statement_timeout is a WARN)"
has "$out" "     1  ruum_api::error: internal error code=internal kind=panic" "a line in the current shape (typed fields) gives its kind, without the location"
has "$out" "     2  ruum_api::error: internal error code=internal kind=database" "one kind per template, with code and kind; ANSI colours and spans removed"
has "$out" "ruum_api::error: internal error code=internal kind=object_store" "the error kind of a 5xx is kept"
has "$out" "panic outside a request" "a panic outside a request counts, without its message"
has "$out" "unclassified message" "a message built at run time is not printed"
for v in hunter2 kati Kati Tamm sesame code=s kind=k Plan.txt invitation 7K3QX9M2AB ABCDEFGHJK ABCDEFGHJ2 x.rs statement_timeout sqlstate location s3cr3t 0190f0e2 23505 nodes_pkey route= /v1/ /Users $'\033'; do
  lacks "$out" "$v"
done
ok "error-log: no name, path, token, reference, ID, route or escape sequence in the text report"

out="$(bash "$CHECK" --summarize ruum-gateway <"$FIX/gateway.txt")"
has "$out" "ruum-gateway: 12 ERROR lines" "counts the ERROR lines of the JSON format, malformed ones and ones without a known level too, not an INFO or WARN line with ERROR in it"
has "$out" "     5  unparsable ERROR line" "a line with ERROR in no known format, broken JSON and JSON without a known level are unparsable, never nothing"
has "$out" "     1  ?: unclassified message" "an ERROR line behind a broken colour code counts, without its text"
has "$out" "ruum_gateway::z: internal error code=internal kind=database" "a JSON line with leading spaces is read"
has "$out" "     2  ruum_gateway::proxy: unclassified message" "JSON kinds; a code that is no snake_case word is dropped"
has "$out" "ruum_gateway::x: unclassified message" "fields that are no object"
has "$out" "unparsable ERROR line" "a broken JSON line with ERROR counts"
has "$out" "ruum_gateway::y: internal error"$'\n' "a code or kind that is not an error code or kind is dropped"
for v in hunter2 a1b2 rm Kati sesame kati $'\033' '[31m' BAD; do
  lacks "$out" "$v"
done
ok "error-log: no value in the JSON report"
out="$(bash "$CHECK" --summarize ruum-egress <"$FIX/egress.txt")"
has "$out" "COUNT 0" "an empty log is 0"

mkdir -p "$TMP/badjq"
printf '#!/bin/sh\nexit 3\n' >"$TMP/badjq/jq"
chmod +x "$TMP/badjq/jq"
rc=0; out="$(PATH="$TMP/badjq:$PATH" bash "$CHECK" --summarize ruum-server <"$FIX/server.txt")" || rc=$?
has "$out" "COUNT ERR" "a failing jq is no pass"
[[ $rc == 2 ]] && ok "error-log: --summarize exits 2 when the lines could not be read" || bad "error-log: --summarize exit $rc after a jq failure"

# The whole check with a fake kubectl: pods of the three apps, one restarted container.
mkdir -p "$TMP/bin" "$TMP/work"
GW='{"items":[{"metadata":{"name":"ruum-gateway-x"},"status":{"startTime":"2026-12-01T08:00:05Z","containerStatuses":[{"name":"gateway","restartCount":0}]}}]}'
fake() {
  local gw="${1:-$GW}" prev="${2:-echo '2026-12-01T07:59:00Z ERROR ruum_server: the database went away'}"
  cat >"$TMP/bin/kubectl" <<FAKE
#!/usr/bin/env bash
echo "\$*" >>"$TMP/calls"
args="\$*"
case "\$args" in
  *"get pods -l app=ruum-server"*) echo '{"items":[{"metadata":{"name":"ruum-server-abc"},"status":{"startTime":"2026-12-01T08:00:00Z","containerStatuses":[{"name":"server","restartCount":1}]}}]}' ;;
  *"get pods -l app=ruum-gateway"*) echo '$gw' ;;
  *"get pods -l app=ruum-egress"*) echo '{"items":[]}' ;;
  *"logs ruum-server-abc -c server --previous"*) $prev ;;
  *"logs ruum-server-abc"*) cat "$FIX/server.txt" ;;
  *"logs ruum-gateway-x"*) cat "$FIX/gateway.txt" ;;
  *) exit 1 ;;
esac
FAKE
  chmod +x "$TMP/bin/kubectl"
}
run() { PATH="$TMP/bin:$PATH" RUUM_STAGING_WORK="$TMP/work" bash "$CHECK"; }
fake
out="$(run)"; rc=$?
[[ $rc == 2 && "$out" == *"FAIL: no observer kubeconfig"* ]] && ok "error-log: no observer kubeconfig, no check (never the admin one)" || bad "error-log: observer required ($rc): $out"
[[ ! -e "$TMP/calls" ]] && ok "error-log: ... and kubectl is not called" || bad "error-log: kubectl called without the observer"
echo x >"$TMP/work/observer.kubeconfig"
out="$(RUUM_STAGING_ERRORS_MAX=12 run)"; rc=$?
has "$out" "FAIL: 23 ERROR lines since the last deploy (threshold 12" "fails above the threshold (with the previous instance of a restarted container)"
[[ $rc == 1 ]] || bad "error-log: exit $rc above the threshold"
has "$out" "ruum-server: 11 ERROR lines (1 pods since 2026-12-01T08:00:00Z, 1 restarts)" "pods, start time and restarts per component"
has "$out" "ruum-egress: no pods" "a component without pods"
! grep -qE 'secret|configmap|exec' "$TMP/calls" && ok "error-log: only pods and logs are read" || bad "error-log: other reads: $(cat "$TMP/calls")"
grep -v -- "--kubeconfig $TMP/work/observer.kubeconfig --request-timeout=60s" "$TMP/calls" | grep -q . && bad "error-log: a call without the observer kubeconfig: $(cat "$TMP/calls")" || ok "error-log: every call uses the observer kubeconfig and a timeout"
out="$(RUUM_STAGING_ERRORS_MAX=25 run)"; rc=$?
[[ $rc == 0 && "$out" == *"PASS: 23 ERROR lines"* ]] && ok "error-log: passes under the threshold" || bad "error-log: pass ($rc): $out"
out="$(RUUM_STAGING_ERRORS_MAX=99 RUUM_STAGING_ERRORS_LIMIT=200 run)"; rc=$?
[[ $rc == 2 && "$out" == *"ruum-server: FAIL the log of a pod could not be read in full"* ]] && ok "error-log: a log over the size limit fails (it may be cut)" || bad "error-log: limit ($rc): $out"
# An alarm fails the check whatever the threshold; its message is one of the code, and no value of its
# line is printed.
DELIVERIES="$HERE/../../../crates/ruum-core/src/providers/deliveries.rs"
alarms="$(sed -n '/^ALARMS=(/,/^)/ s/^  "\(.*\)"$/\1/p' "$CHECK")"
[[ "$(grep -c . <<<"$alarms")" == 2 ]] && ok "error-log: the rule names two alarms" || bad "error-log: alarms: $alarms"
while read -r a; do
  grep -qF "\"$a\"" "$DELIVERIES" && ok "error-log: the code writes: $a" || bad "error-log: the code does not write the alarm: $a"
  line="2026-12-01T08:01:00Z ERROR ruum::providers: $a oldest=\"s3cr3t\""
  out="$(RUUM_STAGING_ERRORS_TEMPLATES=<(printf '%s\n' "$a") bash "$CHECK" --summarize ruum-server <<<"$line")"
  has "$out" "ALARM $a" "an alarm is named: $a"
  lacks "$out" s3cr3t
  printf '%s\n' "$a" "the database went away" >"$TMP/templates"
  fake "$GW" "echo '$line'"
  out="$(RUUM_STAGING_ERRORS_TEMPLATES="$TMP/templates" RUUM_STAGING_ERRORS_MAX=99 run)"; rc=$?
  [[ $rc == 1 && "$out" == *"FAIL: an alarm since the last deploy"* ]] && ok "error-log: one alarm line fails the check: $a" || bad "error-log: alarm ($rc): $out"
done <<<"$alarms"
fake "$GW" 'exit 1'
out="$(RUUM_STAGING_ERRORS_MAX=99 run)"; rc=$?
[[ $rc == 2 && "$out" == *"ruum-server: FAIL the log of a pod could not be read in full"* ]] && ok "error-log: a failed read of a previous container fails" || bad "error-log: previous ($rc): $out"
fake 'not json'
out="$(RUUM_STAGING_ERRORS_MAX=99 run)"; rc=$?
[[ $rc == 2 && "$out" == *"ruum-gateway: FAIL the pod list could not be read"* ]] && ok "error-log: a malformed pod list fails, not 'no pods'" || bad "error-log: pod list ($rc): $out"
for bad_list in '{"items":[{}]}' '{"items":[{"metadata":{"name":"bad;name"},"status":{}}]}' '{"items":[{"metadata":{"name":"g"},"status":{"containerStatuses":[{"name":"x y","restartCount":1}]}}]}' '{"items":{}}' \
  '{"items":[{"metadata":{"name":"g"},"status":{"containerStatuses":[{"name":"g","restartCount":-1}]}}]}' \
  '{"items":[{"metadata":{"name":"g"},"status":{"containerStatuses":[{"name":"g","restartCount":1.5}]}}]}' \
  '{"items":[{"metadata":{"name":"g"},"status":{"containerStatuses":[{"name":"g"}]}}]}'; do
  : >"$TMP/calls"
  fake "$bad_list"
  out="$(RUUM_STAGING_ERRORS_MAX=99 run)"; rc=$?
  [[ $rc == 2 && "$out" == *"ruum-gateway: FAIL the pod list could not be read"* ]] && ok "error-log: a pod list with an unusable entry fails: $bad_list" || bad "error-log: pod entry $bad_list ($rc): $out"
  ! grep -qE 'bad;name|x y' "$TMP/calls" || bad "error-log: an unchecked name reached kubectl"
done
fake '{"items":[{"metadata":{"name":"nope"},"status":{}}]}'
out="$(RUUM_STAGING_ERRORS_MAX=99 run)"; rc=$?
[[ $rc == 2 && "$out" == *"ruum-gateway: FAIL the log of a pod could not be read"* ]] && ok "error-log: unreadable logs fail (no pass on silence)" || bad "error-log: unreadable ($rc): $out"
exit $failed
