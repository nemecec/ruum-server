#!/usr/bin/env bash
# Tests of ops/report-replicas-check.sh (card GW-SHARED, backlog T-326), offline with a fake
# kubectl (pods, port-forward) and a fake curl (two gateway pods): pods that share the report
# state pass in both orders; pods that keep it to themselves fail; the session's 503 without the
# gateway's credential fails (staging 2026-12-20, card REPORT-5); a frame that gets a code fails;
# fewer than two ready pods fail; no code, cookie or token is printed; no state, code, cookie or
# token is in a curl's arguments or (with the names exported by the caller) in its environment
# (Kimi review of REPORT-5); every request has the X-Forwarded-For of the test address (card
# REPORT-6); no host SKIPs.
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
# The fake curl logs its arguments to $TMP/argv and the variables of the check's names in its
# environment to $TMP/env; it reads url, header and data from a config on stdin (-K -) as curl
# does (values in double quotes, \" for a quote).
cat >"$TMP/bin/curl" <<FAKE
#!/usr/bin/env bash
printf '%s\n' "\$@" >>"$TMP/argv"
env | grep -E '^(state|code|loc|cookie|csrf)=' >>"$TMP/env"
out=/dev/null hdr=/dev/null data="" url="" headers=""
while [[ \$# -gt 0 ]]; do
  case "\$1" in
    -o) out="\$2"; shift 2 ;;
    -D) hdr="\$2"; shift 2 ;;
    -H) headers+="\$2"\$'\n'; shift 2 ;;
    --data) data="\$2"; shift 2 ;;
    -K)
      [[ "\$2" == - ]] || { echo "curl: only -K - is faked" >&2; exit 2; }
      while IFS= read -r line; do
        key="\${line%% = *}" val="\${line#* = \"}"
        val="\${val%\"}" val="\${val//\\\\/}"
        case "\$key" in
          url) url="\$val" ;;
          header) headers+="\$val"\$'\n' ;;
          data) data="\$val" ;;
          *) echo "curl: unexpected config \$key" >&2; exit 2 ;;
        esac
      done
      shift 2 ;;
    -w | --max-time) shift 2 ;;
    -*) shift ;;
    *) url="\$1"; shift ;;
  esac
done
mode="\$(cat "$TMP/mode")"
[[ "\$headers" == *"X-Forwarded-For: 192.0.2.1"\$'\n'* ]] && echo with >>"$TMP/xff" || echo "without: \${url%%\?*}" >>"$TMP/xff"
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
  rm -rf "$TMP/codes" "$TMP/argv" "$TMP/env" "$TMP/xff"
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
# Card REPORT-6 (backlog T-348): 4 requests of each order and the frame, each with the test address.
[[ "$(grep -c '^with$' "$TMP/xff")" == 9 ]] && ! grep -q '^without' "$TMP/xff" &&
  ok "report-replicas: every request has the X-Forwarded-For of the test address" ||
  bad "report-replicas: requests without the test address: $(sort "$TMP/xff" | uniq -c)"
[[ "$out" != *code[0-9]* && "$out" != *sessvalue42* && "$out" != *csrfvalue42* ]] &&
  ok "report-replicas: no code, cookie or token in the output" || bad "report-replicas: a value is printed: $out"
# The values: the state (48 hex digits), a code, the session cookie, the CSRF token.
leaks='state=|[0-9a-f]{48}|code[0-9]|sessvalue42|csrfvalue42'
[[ -s "$TMP/argv" ]] && ! grep -Eq "$leaks" "$TMP/argv" &&
  ok "report-replicas: no state, code, cookie or token in a curl's arguments" ||
  bad "report-replicas: a value is in a curl's arguments: $(grep -Ec "$leaks" "$TMP/argv" 2>/dev/null) lines"

# The caller exported the names of the check's variables: no curl sees a generated value.
rc=0
rm -rf "$TMP/codes" "$TMP/argv" "$TMP/env"
out="$(export state=callerstate code=callercode loc=callerloc cookie=callercookie csrf=callercsrf
  PATH="$TMP/bin:$PATH" RUUM_REPORT_HOST=board.plaza.apps.staging.ruumapps.net \
  RUUM_SECRETS_FILE=/nonexistent bash "$CHECK" 2>&1)" || rc=$?
callers='^(state=callerstate|code=callercode|loc=callerloc|cookie=callercookie|csrf=callercsrf)$'
[[ $rc == 0 ]] && grep -q '^state=callerstate$' "$TMP/env" && ! grep -Evq "$callers" "$TMP/env" &&
  ok "report-replicas: no generated value in a curl's environment" ||
  bad "report-replicas: exported names: exit $rc: $(grep -Evc "$callers" "$TMP/env" 2>/dev/null) other lines"

# Kimi review of REPORT-6: a shell trace prints none of the values either.
rm -rf "$TMP/codes"
rc=0
out="$(PATH="$TMP/bin:$PATH" RUUM_REPORT_HOST=board.plaza.apps.staging.ruumapps.net \
  RUUM_SECRETS_FILE=/nonexistent bash -x "$CHECK" 2>&1)" || rc=$?
[[ $rc == 0 && "$out" == *"report replicas: all checks passed"* ]] && ! grep -Eq "$leaks" <<<"$out" &&
  ok "report-replicas: bash -x prints no state, code, cookie or token" || bad "report-replicas: bash -x: exit $rc, or a value is printed"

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
