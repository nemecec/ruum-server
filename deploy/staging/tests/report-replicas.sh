#!/usr/bin/env bash
# Tests of ops/report-replicas-check.sh (card GW-SHARED, backlog T-326), offline with a fake
# kubectl (pods, port-forward) and a fake curl (two gateway pods): pods that share the report
# state pass in both orders; pods that keep it to themselves fail; the session's 503 without the
# gateway's credential fails (staging 2026-12-20, card REPORT-5); a frame that gets a code fails;
# fewer than two ready pods fail; no code, cookie or token is printed; no host SKIPs.
# Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/report-replicas-check.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
mkdir -p "$TMP/bin"

# The fake cluster: $TMP/pods (lines "<name> <Ready>"), $TMP/mode (shared, perpod, nocred or
# framecode). Pod gw-a forwards to port 1111, gw-b to 2222.
cat >"$TMP/bin/kubectl" <<FAKE
#!/usr/bin/env bash
case " \$* " in
  *" get pods "*) cat "$TMP/pods" ;;
  *" port-forward "*)
    for a in "\$@"; do case "\$a" in pod/gw-a) p=1111 ;; pod/gw-b) p=2222 ;; esac; done
    echo "Forwarding from 127.0.0.1:\$p -> 8494"
    exec sleep 30 ;;
  *) echo "kubectl: unexpected \$*" >&2; exit 1 ;;
esac
FAKE
cat >"$TMP/bin/curl" <<FAKE
#!/usr/bin/env bash
out=/dev/null hdr=/dev/null data="" url="" headers=""
while [[ \$# -gt 0 ]]; do
  case "\$1" in
    -o) out="\$2"; shift 2 ;;
    -D) hdr="\$2"; shift 2 ;;
    -H) headers+="\$2"\$'\n'; shift 2 ;;
    --data) data="\$2"; shift 2 ;;
    -w | --max-time) shift 2 ;;
    -*) shift ;;
    *) url="\$1"; shift ;;
  esac
done
mode="\$(cat "$TMP/mode")"
port="\${url#http://127.0.0.1:}"; port="\${port%%/*}"
scope=shared; [[ "\$mode" == perpod ]] && scope="\$port"
mkdir -p "$TMP/codes/\$scope"
answer() { printf 'HTTP/1.1 %s\r\n%s\r\n' "\$1" "\$2" >"\$hdr"; printf '%s' "\$3" >"\$out"; printf '%s' "\$1"; }
case "\$url" in
  */.ruum/v1/reports/handoff\?state=*)
    st="\${url#*state=}"
    if [[ "\$headers" != *"Sec-Fetch-Dest: document"* && "\$mode" != framecode ]]; then answer 400 "" ""; exit 0; fi
    code="code\$RANDOM\$RANDOM"
    : >"$TMP/codes/\$scope/\$code"
    answer 302 "Location: https://staging.ruum.space/report/callback?code=\$code&state=\$st" "" ;;
  */.ruum-report/v1/session)
    [[ "\$mode" == nocred ]] && { answer 503 "" '{"error":{"code":"unavailable"}}'; exit 0; }
    code="\$(sed -n 's/.*"code":"\([A-Za-z0-9]*\)".*/\1/p' <<<"\$data")"
    if [[ -n "\$code" && -f "$TMP/codes/\$scope/\$code" ]]; then
      rm -f "$TMP/codes/\$scope/\$code"
      answer 201 "Set-Cookie: __Host-ruum_report=sessvalue42; Path=/; Secure; HttpOnly" '{"csrf_token":"csrfvalue42"}'
    else
      answer 400 "" '{"error":{"code":"bad_request"}}'
    fi ;;
  */.ruum-report/v1/preview)
    if [[ "\$headers" == *"__Host-ruum_report=sessvalue42"* && "\$headers" == *"Ruum-Report-Csrf: csrfvalue42"* ]]; then
      answer 200 "" '{"records":[]}'
    else
      answer 401 "" ""
    fi ;;
  *) answer 404 "" "" ;;
esac
FAKE
chmod +x "$TMP/bin/kubectl" "$TMP/bin/curl"

run() {
  rc=0
  rm -rf "$TMP/codes"
  out="$(PATH="$TMP/bin:$PATH" RUUM_REPORT_HOST=board.plaza.apps.staging.ruumapps.net \
    RUUM_SECRETS_FILE=/nonexistent bash "$CHECK" 2>&1)" || rc=$?
}
has() { [[ "$out" == *"$1"* ]] && ok "report-replicas: $2" || bad "report-replicas: $2: $out"; }
printf 'gw-a True\ngw-b True\n' >"$TMP/pods"

echo shared >"$TMP/mode"
run
[[ $rc == 0 ]] && has "report replicas: all checks passed" "pods that share the report state pass" || bad "report-replicas: shared: exit $rc: $out"
has "PASS gw-a -> gw-b: handoff, session and preview across the two pods" "the order A then B is checked"
has "PASS gw-b -> gw-a: handoff, session and preview across the two pods" "the order B then A is checked"
has "PASS a handoff from a frame answers 400" "the frame is checked"
[[ "$out" != *code[0-9]* && "$out" != *sessvalue42* && "$out" != *csrfvalue42* ]] &&
  ok "report-replicas: no code, cookie or token in the output" || bad "report-replicas: a value is printed: $out"

echo perpod >"$TMP/mode"
run
[[ $rc == 1 ]] && has "FAIL gw-a -> gw-b: the code of one pod answered 400 on the other pod (want 201)" "pods that keep codes to themselves fail" ||
  bad "report-replicas: per pod: exit $rc: $out"
[[ "$out" != *"all checks passed"* ]] || bad "report-replicas: a failed run says all checks passed"

echo nocred >"$TMP/mode"
run
[[ $rc == 1 ]] && has "answered 503 on the other pod (want 201)" "the session's 503 without the gateway's credential fails" ||
  bad "report-replicas: no credential: exit $rc: $out"

echo framecode >"$TMP/mode"
run
[[ $rc == 1 ]] && has "FAIL a handoff from a frame answered 302 (want 400)" "a frame that gets a code fails" ||
  bad "report-replicas: frame: exit $rc: $out"

echo shared >"$TMP/mode"
printf 'gw-a True\ngw-b False\n' >"$TMP/pods"
run
[[ $rc == 1 ]] && has "FAIL fewer than 2 ready ruum-gateway pods (1)" "one ready pod fails" || bad "report-replicas: one pod: exit $rc: $out"

rc=0
out="$(PATH="$TMP/bin:$PATH" RUUM_REPORT_HOST='' RUUM_SECRETS_FILE=/nonexistent bash "$CHECK" 2>&1)" || rc=$?
[[ $rc == 0 && "$out" == SKIP* ]] && ok "report-replicas: no report host SKIPs" || bad "report-replicas: no host: exit $rc: $out"

[[ $failed == 0 ]] && echo "report-replicas: all tests passed"
exit "$failed"
