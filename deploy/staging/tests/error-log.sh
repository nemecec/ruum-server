#!/usr/bin/env bash
# Tests of ops/error-log-check.sh (card ERR-1), offline: the kinds of ERROR lines carry no value,
# the counts and the threshold, and the pods and logs come from a fake kubectl. Needs jq.
# Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/error-log-check.sh"
FIX="$HERE/fixtures/error-log"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

out="$(bash "$CHECK" --summarize ruum-server <"$FIX/server.txt")"
[[ "$out" == *"ruum-server: 6 ERROR lines"* ]] && ok "error-log: counts the ERROR lines of the text format (not INFO, not WARN)" || bad "error-log: count: $out"
[[ "$out" == *"     2  ruum_api::error: internal error code=internal kind=database"* ]] && ok "error-log: one kind per message, code and kind, ANSI colours and span fields removed" || bad "error-log: kinds: $out"
[[ "$out" == *"ruum_api::error: internal error code=internal kind=object_store"* ]] && ok "error-log: the error kind of a 5xx is kept" || bad "error-log: object_store kind: $out"
[[ "$out" == *"panic outside a request"* ]] && ok "error-log: a panic outside a request counts, without its message" || bad "error-log: panic: $out"
[[ "$out" == *"ruum_core::mail: could not send the invitation to <redacted> via <url>"* ]] && ok "error-log: email addresses and URLs removed from a message" || bad "error-log: mail kind: $out"
[[ "$out" == *"ruum_core::jobs: job N failed"* ]] && ok "error-log: IDs removed, fields cut" || bad "error-log: jobs kind: $out"
for v in hunter2 kati 7K3QX9M2AB ABCDEFGHJK s3cr3t 0190f0e2 23505 nodes_pkey route= /v1/ $'\033'; do
  [[ "$out" != *"$v"* ]] || bad "error-log: the value '$v' reached the report: $out"
done
ok "error-log: no value, reference, ID, route or escape sequence in the text report"
out="$(bash "$CHECK" --summarize ruum-gateway <"$FIX/gateway.txt")"
[[ "$out" == *"ruum-gateway: 3 ERROR lines"* ]] && ok "error-log: counts the ERROR lines of the JSON format" || bad "error-log: gateway count: $out"
[[ "$out" == *"     2  ruum_gateway::proxy: upstream failed for host N connection refused"* ]] && ok "error-log: JSON kinds, a code that is no snake_case word is dropped" || bad "error-log: gateway kinds: $out"
for v in hunter2 a1b2 rm $'\033' '[31m'; do
  [[ "$out" != *"$v"* ]] || bad "error-log: the value '$v' reached the gateway report: $out"
done
out="$(bash "$CHECK" --summarize ruum-egress <"$FIX/egress.txt")"
[[ "$out" == *"ruum-egress: 0 ERROR lines"* && "$out" == *"COUNT 0"* ]] && ok "error-log: an empty log is 0" || bad "error-log: empty: $out"

# The whole check with a fake kubectl: pods of the three apps, one restarted container.
mkdir -p "$TMP/bin"
cat >"$TMP/bin/kubectl" <<FAKE
#!/usr/bin/env bash
echo "\$*" >>"$TMP/calls"
args="\$*"
case "\$args" in
  *"get pods -l app=ruum-server"*) echo '{"items":[{"metadata":{"name":"ruum-server-abc"},"status":{"startTime":"2026-12-01T08:00:00Z","containerStatuses":[{"name":"server","restartCount":1}]}},{"metadata":{"name":"bad;name"},"status":{}}]}' ;;
  *"get pods -l app=ruum-gateway"*) echo '{"items":[{"metadata":{"name":"ruum-gateway-x"},"status":{"startTime":"2026-12-01T08:00:05Z","containerStatuses":[{"name":"gateway","restartCount":0}]}}]}' ;;
  *"get pods -l app=ruum-egress"*) echo '{"items":[]}' ;;
  *"logs ruum-server-abc -c server --previous"*) echo '2026-12-01T07:59:00Z ERROR ruum_server: the database went away' ;;
  *"logs ruum-server-abc"*) cat "$FIX/server.txt" ;;
  *"logs ruum-gateway-x"*) cat "$FIX/gateway.txt" ;;
  *) exit 1 ;;
esac
FAKE
chmod +x "$TMP/bin/kubectl"
mkdir -p "$TMP/work"
out="$(PATH="$TMP/bin:$PATH" RUUM_STAGING_WORK="$TMP/work" RUUM_STAGING_ERRORS_MAX=9 bash "$CHECK")"
rc=$?
[[ $rc == 1 && "$out" == *"FAIL: 10 ERROR lines since the last deploy (threshold 9"* ]] && ok "error-log: fails above the threshold (with the previous instance of a restarted container)" || bad "error-log: threshold ($rc): $out"
[[ "$out" == *"ruum-server: 7 ERROR lines (1 pods since 2026-12-01T08:00:00Z, 1 restarts)"* ]] && ok "error-log: pods, start time and restarts per component" || bad "error-log: header: $out"
[[ "$out" == *"ruum-egress: no pods"* ]] && ok "error-log: a component without pods" || bad "error-log: egress: $out"
! grep -q 'bad;name' "$TMP/calls" && ok "error-log: an unchecked pod name never reaches kubectl" || bad "error-log: bad pod name used"
! grep -qE 'secret|configmap|exec' "$TMP/calls" && ok "error-log: only pods and logs are read" || bad "error-log: other reads: $(cat "$TMP/calls")"
out="$(PATH="$TMP/bin:$PATH" RUUM_STAGING_WORK="$TMP/work" RUUM_STAGING_ERRORS_MAX=20 bash "$CHECK")"
rc=$?
[[ $rc == 0 && "$out" == *"PASS: 10 ERROR lines"* ]] && ok "error-log: passes under the threshold" || bad "error-log: pass ($rc): $out"
: >"$TMP/work/observer.kubeconfig"
echo x >"$TMP/work/observer.kubeconfig"
: >"$TMP/calls"
PATH="$TMP/bin:$PATH" RUUM_STAGING_WORK="$TMP/work" RUUM_STAGING_ERRORS_MAX=20 bash "$CHECK" >/dev/null
grep -q -- "--kubeconfig $TMP/work/observer.kubeconfig" "$TMP/calls" && ok "error-log: uses the observer's kubeconfig when it exists" || bad "error-log: observer kubeconfig: $(cat "$TMP/calls")"
sed 's/logs ruum-gateway-x/logs nope/' "$TMP/bin/kubectl" >"$TMP/bin/k2" && mv "$TMP/bin/k2" "$TMP/bin/kubectl" && chmod +x "$TMP/bin/kubectl"
out="$(PATH="$TMP/bin:$PATH" RUUM_STAGING_WORK="$TMP/work" RUUM_STAGING_ERRORS_MAX=99 bash "$CHECK")"
rc=$?
[[ $rc == 2 && "$out" == *"ruum-gateway: FAIL the logs of a pod could not be read"* ]] && ok "error-log: unreadable logs fail (no pass on silence)" || bad "error-log: unreadable ($rc): $out"
exit $failed
