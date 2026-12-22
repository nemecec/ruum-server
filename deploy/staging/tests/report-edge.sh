#!/usr/bin/env bash
# Tests of ops/report-edge-check.sh (card REPORT-6, backlog T-348), offline with a fake kubectl
# (pods and logs), curl (the edge) and openssl: a counted handoff and clean logs pass; the
# gateway's warning in any pod's log, also from before a restart, fails; a handoff without a code
# fails; a log that cannot be read is an ERROR (exit 2), never a pass; an empty or foreign log, a
# pod list of another shape and pods that change fail; no state, code or log line is printed; no
# host SKIPs. The text looked for is the one in the gateway's code. Needs jq.
# Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/report-edge-check.sh"
ADDRESS="$HERE/../../../crates/ruum-gateway/src/reports/address.rs"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
mkdir -p "$TMP/bin" "$TMP/work"
echo fake >"$TMP/work/observer.kubeconfig"

# The text of the check is the start of PROXY_WARNING (a Rust string with a line continuation).
code_text="$(awk '/pub const PROXY_WARNING: &str/ { on = 1 } on { print } on && /;$/ { exit }' "$ADDRESS" |
  sed -e '1s/^[^"]*"//' -e 's/";$//' -e 's/\\$//' -e 's/^ *//' | tr -d '\n')"
check_text="$(sed -n "s/^WARNING='\(.*\)'\$/\1/p" "$CHECK")"
[[ ${#check_text} -gt 40 && "$code_text" == "$check_text"* ]] &&
  ok "report-edge: the check looks for the gateway's own text" ||
  bad "report-edge: the check looks for '$check_text', the code logs '$code_text'"

started="$(sed -n "s/^STARTED='\(.*\)'\$/\1/p" "$CHECK")"
[[ -n "$started" ]] && grep -rqF "\"$started\"" "$HERE/../../../crates/ruum-gateway/src/main.rs" "$HERE/../../../crates/ruum-gateway/src/lib.rs" &&
  ok "report-edge: the start line is the gateway's own" || bad "report-edge: the gateway does not log '$started'"

cat >"$TMP/bin/kubectl" <<FAKE
#!/usr/bin/env bash
echo "\$*" >>"$TMP/calls"
case " \$* " in
  *" --kubeconfig $TMP/work/observer.kubeconfig "*) ;;
  *) echo "kubectl: not the observer" >&2; exit 1 ;;
esac
case " \$* " in
  *" get pods "*)
    if [[ -f "$TMP/read" && -f "$TMP/pods3.json" ]]; then cat "$TMP/pods3.json"
    elif [[ -f "$TMP/asked" && -f "$TMP/pods2.json" ]]; then cat "$TMP/pods2.json"; else cat "$TMP/pods.json"; fi ;;
  *" logs "*)
    f="$TMP/log"; touch "$TMP/read"
    for a in "\$@"; do case "\$a" in gw-*) f+="-\$a" ;; --previous) f+="-previous" ;; esac; done
    [[ -f "\$f" ]] || { echo "Unable to connect to the server: net/http: TLS handshake timeout" >&2; exit 1; }
    cat "\$f" ;;
  *) echo "kubectl: unexpected \$*" >&2; exit 1 ;;
esac
FAKE
cat >"$TMP/bin/curl" <<FAKE
#!/usr/bin/env bash
printf '%s\n' "\$@" >>"$TMP/argv"
env | grep '^state=' >>"$TMP/env"
hdr=/dev/null
while [[ \$# -gt 0 ]]; do case "\$1" in -D) hdr="\$2"; shift 2 ;; *) shift ;; esac; done
cat >"$TMP/config"
touch "$TMP/asked"
st="\$(sed -n 's/.*state=\([0-9a-f]*\)".*/\1/p' "$TMP/config")"
code="\$(cat "$TMP/status")"
loc="\$(cat "$TMP/location")"
printf 'HTTP/2 %s\r\nlocation: %s\r\n\r\n' "\$code" "\${loc/STATE/\$st}" >"\$hdr"
printf '%s' "\$code"
FAKE
printf '#!/bin/sh\ncase "$1" in rand) echo %s ;; x509) echo "issuer=CN=Test" ;; *) echo ;; esac\n' \
  "$(printf 'ab%.0s' $(seq 24))" >"$TMP/bin/openssl"
chmod +x "$TMP/bin/"*

pod() { printf '{"metadata":{"name":"%s","uid":"%s"},"status":{"containerStatuses":[{"name":"gateway","restartCount":%s}]}}' "$1" "$2" "$3"; }
UA=00000000-0000-4000-8000-00000000000a UB=00000000-0000-4000-8000-00000000000b UC=00000000-0000-4000-8000-00000000000c
START='{"timestamp":"2026-12-21T04:54:01Z","level":"INFO","fields":{"message":"the app gateway listens","addr":"0.0.0.0:8494"},"target":"ruum_gateway"}'
WARN='{"timestamp":"2026-12-21T04:57:01Z","level":"WARN","fields":{"message":"'"$code_text"'"},"target":"ruum::gateway"}'
# setup: two healthy pods, clean logs, an edge that gives a code.
setup() {
  rm -f "$TMP"/log-* "$TMP/pods2.json" "$TMP/pods3.json"
  printf '{"items":[%s,%s]}' "$(pod gw-a $UA 0)" "$(pod gw-b $UB 0)" >"$TMP/pods.json"
  echo "$START" >"$TMP/log-gw-a"
  echo "$START" >"$TMP/log-gw-b"
  echo 302 >"$TMP/status"
  echo 'https://staging.ruum.space/report/callback?code=codevalue42&state=STATE' >"$TMP/location"
}
run() {
  rc=0
  rm -f "$TMP/asked" "$TMP/read" "$TMP/argv" "$TMP/env" "$TMP/config" "$TMP/calls"
  out="$(PATH="$TMP/bin:$PATH" RUUM_REPORT_HOST=board.plaza.apps.staging.ruumapps.net RUUM_STAGING_PUBLIC=staging.ruum.space \
    RUUM_SECRETS_FILE=/nonexistent RUUM_STAGING_WORK="$TMP/work" RUUM_REPORT_LOG_WAIT=0 KUBE_READ_PAUSE=0 KUBE_READ_TRIES=2 \
    bash "$CHECK" 2>&1)" || rc=$?
}
# want CODE TEXT WHAT: the exit status and a text of the output; a failed run never says it passed.
want() {
  if [[ $rc == "$1" && "$out" == *"$2"* ]] && { [[ $rc == 0 ]] || [[ "$out" != *"all checks passed"* ]]; }; then
    ok "report-edge: $3"
  else
    bad "report-edge: $3: exit $rc: $out"
  fi
}

setup; run
want 0 "report edge: all checks passed" "a counted handoff and clean logs pass"
[[ "$out" == *"in 2 gateway logs"* ]] && ok "report-edge: both pods' logs are read" || bad "report-edge: logs read: $out"
grep -qx 'url = "https://board.plaza.apps.staging.ruumapps.net/.ruum/v1/reports/handoff?state=[0-9a-f]*"' "$TMP/config" &&
  ! grep -qi 'forwarded' "$TMP/config" &&
  ok "report-edge: the request goes to the public host and brings no X-Forwarded-For" || bad "report-edge: the request: $(cat "$TMP/config")"
[[ "$out" != *codevalue42* && "$out" != *abababab* && "$out" != *listens* ]] && ! grep -q abababab "$TMP/argv" && [[ ! -s "$TMP/env" ]] &&
  ok "report-edge: no state, code or log line in the output, no state in curl's arguments or environment" || bad "report-edge: a value leaked: $out"

setup; echo "$WARN" >>"$TMP/log-gw-b"; run
want 1 "FAIL report edge: gw-b logged 1 times" "the warning in one pod's log fails"
[[ "$out" != *04:57:01* ]] && ok "report-edge: the log line is not printed" || bad "report-edge: a log line is printed: $out"
setup; printf '{"items":[%s,%s]}' "$(pod gw-a $UA 1)" "$(pod gw-b $UB 0)" >"$TMP/pods.json"
printf '%s\n%s\n' "$START" "$WARN" >"$TMP/log-gw-a-previous"; run
want 1 "FAIL report edge: gw-a before its restart logged 1 times" "the warning from before a restart fails"
setup; printf '{"items":[%s,%s]}' "$(pod gw-a $UA 2)" "$(pod gw-b $UB 0)" >"$TMP/pods.json"; echo "$START" >"$TMP/log-gw-a-previous"; run
want 1 "gw-a restarted 2 times" "a second restart, whose first log is gone, fails"
setup; printf '{"items":[%s,%s]}' "$(pod gw-a $UA 1)" "$(pod gw-b $UB 0)" >"$TMP/pods.json"; echo "$START" >"$TMP/log-gw-a-previous"; run
want 0 "in 3 gateway logs" "one restart with both logs clean passes"
setup; echo "2026-12-21 WARN ruum::gateway: $code_text" >>"$TMP/log-gw-a"; run
want 1 "gw-a logged 1 times" "the warning in a line that is no JSON fails"
setup; echo '{"level":"INFO","fields":{"message":"x","path":"/'"$check_text"'"},"target":"ruum_gateway::proxy"}' >>"$TMP/log-gw-a"; run
want 0 "all checks passed" "the text in another field of a JSON line is not the warning"

for s in 400 429 503 000; do
  setup; echo "$s" >"$TMP/status"; run
  want 1 "answered $s (want 302" "a handoff that answers $s fails"
done
for l in '/.ruum/v1/auth/start?rd=x' 'https://stagingxruum.space/report/callback?code=c&state=STATE' 'https://staging.ruum.space/report/callback?code=&state=STATE' \
  'https://staging.ruum.space/report/callback?code=c' 'https://staging.ruum.space/report/callback?code=c&' 'https://staging.ruum.space/report/callback?code=c&state=0123' \
  'https://staging.ruum.space/report/callback?code=c&state=STATE&state=0'; do
  setup; echo "$l" >"$TMP/location"; run
  want 1 "FAIL report edge: a handoff through the edge" "a redirect to $l fails"
done

setup; rm "$TMP/log-gw-b"; run
want 2 "ERROR report edge: could not read the log of gw-b: Unable to connect to the server: net/http: TLS handshake timeout (a cluster read, not a check result)" "a log that cannot be read is an ERROR"
setup; : >"$TMP/log-gw-b"; run
want 2 "could not read the log of gw-b" "an empty log is no pass"
setup; echo "Defaulted container" >"$TMP/log-gw-b"; run
want 1 "the log of gw-b does not have the gateway's start line" "a log of another shape fails"
setup; echo '{"timestamp":"2026-12-22T04:54:01Z","level":"INFO","fields":{"message":"later"},"target":"ruum::gateway"}' >"$TMP/log-gw-b"; run
want 1 "the log of gw-b does not have the gateway's start line" "a rotated log (later lines only) fails"
setup; echo '{"items":[]}' >"$TMP/pods.json"; run
want 1 "no ruum-gateway pod" "no pod fails"
setup; echo '{"items":[{"metadata":{"name":"gw-a; rm"}}]}' >"$TMP/pods.json"; run
want 1 "no ruum-gateway pod" "a pod list of another shape fails"
setup; printf '{"items":[%s,%s]}' "$(pod gw-a $UA 0)" "$(pod gw-c $UC 0)" >"$TMP/pods2.json"; echo "$START" >"$TMP/log-gw-c"; run
want 1 "the ruum-gateway pods changed during the check" "a pod that went away with its log fails"
setup; printf '{"items":[%s,%s]}' "$(pod gw-a $UA 1)" "$(pod gw-b $UB 0)" >"$TMP/pods3.json"; run
want 1 "the ruum-gateway pods changed while their logs were read" "a restart while the logs are read fails"

setup
rc=0; out="$(PATH="$TMP/bin:$PATH" RUUM_REPORT_HOST='' RUUM_SECRETS_FILE=/nonexistent bash "$CHECK" 2>&1)" || rc=$?
[[ $rc == 0 && "$out" == "SKIP report edge: no RUUM_REPORT_HOST"* ]] && ok "report-edge: no report host SKIPs" || bad "report-edge: no host: exit $rc: $out"
rc=0; out="$(PATH="$TMP/bin:$PATH" RUUM_REPORT_HOST=a.example RUUM_SECRETS_FILE=/nonexistent RUUM_STAGING_WORK=/nonexistent bash "$CHECK" 2>&1)" || rc=$?
want 1 "no observer kubeconfig" "no observer kubeconfig fails"

[[ $failed == 0 ]] && echo "report-edge: all tests passed"
exit "$failed"
