#!/usr/bin/env bash
# Tests of card OPS-12, offline: ops/app-call.sh (a test app without a place in its space, and a first
# call that fails), ops/smoke-apps.sh with it (fake curl, openssl and dig), and status.sh --checks (which
# apps the checks wake, and the jobs check beside the others). The other checks have their cases in
# their own tests (runtime-api-check.sh, egress-check.sh, jobs-check.sh).
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
ROOT="$(cd "$STG/../.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   app-call: %s\n' "$*"; }
bad() { printf 'FAIL app-call: %s\n' "$*"; failed=1; }

# --- the texts ---------------------------------------------------------------------------------
# The gateway and the runtime API give the texts; a changed text would turn "no place" into a FAIL.
. "$STG/ops/app-call.sh"
over="$(sed -n '/^pub fn over_limit(/,/^}/s/^ *"\(This app .*\)",$/\1/p' "$ROOT/crates/ruum-gateway/src/pages.rs")"
starting="$(sed -n 's/^ *"\(This app is starting\. .*\)",$/\1/p' "$ROOT/crates/ruum-gateway/src/pages.rs")"
inner() { sed -n "/^        ApiCallAnswer::$1/,/^        }/s/^ *\"\\(the called app .*\\)\",\$/\\1/p" "$ROOT/crates/ruum-runtime-api/src/internal.rs"; }
# The page of the gateway, and the error object of the runtime API, as the sources make them.
head="$(sed -n '/^pub fn page(/,/^}/s/^ *"\(<!doctype.*\)",$/\1/p' "$ROOT/crates/ruum-gateway/src/pages.rs" | sed 's/\\"/"/g; s/{code}/503/')"
html() { printf '%s' "${head/\{message\}/$1}"; }
json() { jq -nc --arg m "$1" '{error: {code: "unavailable", message: $m, hint: null}}'; }
[[ "$head" == *'<title>503</title><p>{message}</p>' ]] || bad "the gateway's page has another form: '$head'"
[[ "$(grep -cE '"(code|message|hint)": self\.' "$ROOT/crates/ruum-runtime-api/src/api.rs")" == 3 ]] || bad "the runtime API's error object has another form"
[[ -n "$over" && "$(app_state 503 "$(html "$over")")" == busy ]] && ok "the gateway's page of a full space is 'busy'" || bad "the gateway's page of a full space: '$over'"
[[ -n "$starting" && "$(app_state 503 "$(html "$starting")")" == starting ]] && ok "the gateway's page of a starting app is 'starting'" || bad "the gateway's page of a starting app: '$starting'"
[[ -n "$(inner OverLimit)" && "$(app_state 503 "$(json "$(inner OverLimit)")")" == busy ]] && ok "the runtime API's answer for a full space is 'busy'" || bad "the runtime API's OverLimit: '$(inner OverLimit)'"
[[ -n "$(inner Starting)" && "$(app_state 503 "$(json "$(inner Starting)")")" == starting ]] && ok "the runtime API's answer for a starting app is 'starting'" || bad "the runtime API's Starting: '$(inner Starting)'"
[[ "$(app_state 200 "$(html "$over")") $(app_state 502 "$(html "$over")") $(app_state 503 'something else') $(app_state 503 "$(html 'This app is busy. Try again in a moment.')") $(app_state 503 "")" == "other other other other other" ]] &&
  ok "the text with another status, and another 503, are not a missing place" || bad "another status or text counts as a missing place"
[[ "$(app_state 503 "$over") $(app_state 503 "my app: $(html "$over")") $(app_state 503 "$(inner OverLimit)") $(app_state 503 "$(json "it says: $(inner OverLimit)")") $(app_state 503 "$(jq -nc --arg m "$(inner OverLimit)" '{error: $m}')") $(app_state 503 "$(json "$(inner OverLimit)" | jq -c '.error.trace = 1')") $(app_state 503 "$(json "$(inner OverLimit)" | jq -c '.error.hint = "x"')")" == "other other other other other other other" ]] &&
  ok "an app's own 503 that holds one of the texts is a fault, not a missing place" || bad "a part of a body counts as a missing place"
grep -rqF -e "$over" -e "$(inner OverLimit)" "$STG/testapps"; rc=$?
[[ $rc == 1 ]] && ok "no test app holds the text of a full space" || bad "a test app holds the text of a full space, or the search failed (grep $rc)"

for v in RUUM_APP_BUSY_WAIT=x RUUM_APP_RETRY_WAIT=-1; do
  env "$v" bash -c '. "$1"' _ "$STG/ops/app-call.sh" 2>/dev/null; [[ $? == 64 ]] && ok "a bad setting stops the check ($v)" || bad "a bad setting passes ($v)"
done

# --- smoke-apps.sh -----------------------------------------------------------------------------
mkdir -p "$TMP/bin"
printf '#!/usr/bin/env bash\n[[ "$2" == A ]] && echo 192.0.2.1\nexit 0\n' >"$TMP/bin/dig"
printf '#!/usr/bin/env bash\nexit 0\n' >"$TMP/bin/sleep"
cat >"$TMP/bin/openssl" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "rand -hex 4") echo 0a0b0c0d ;;
  s_client*app.apps.staging*) echo 'BEGIN CERTIFICATE' ;;
  s_client*) : ;;
  *"-noout -issuer") echo 'issuer=CN=Test CA' ;;
  *"-noout -text") grep -q CERT && echo 'DNS:app.apps.staging.ruumapps.net' ;;
esac
EOF
# answers: one line per call, "<status>[/<exit status of curl>] <text>"; the last one stays. With an exit status
# the transfer broke after this text.
cat >"$TMP/bin/curl" <<'EOF'
#!/usr/bin/env bash
line="$(head -n 1 "$S/answers")"; [[ "$(wc -l <"$S/answers")" -le 1 ]] || { sed 1d "$S/answers" >"$S/a"; mv "$S/a" "$S/answers"; }
echo "$line" >>"$S/given"
code="${line%% *}" rc=0; [[ "$code" != */* ]] || { rc="${code#*/}" code="${code%/*}"; }
case "$*" in
  *"-D -"*) printf 'HTTP/2 %s\r\nstrict-transport-security: max-age=31536000\r\n\r\n' "$code" ;;
  *) printf '%s\n%s' "${line#* }" "$code" ;;
esac
exit "$rc"
EOF
chmod +x "$TMP/bin/"*
smoke() { # smoke ANSWER...
  export S="$TMP/s"; rm -rf "$S"; mkdir -p "$S"; printf '%s\n' "$@" >"$S/answers"
  RC=0; OUT="$(env PATH="$TMP/bin:$PATH" RUUM_SECRETS_FILE=/none RUUM_STAGING_SMOKE_NODE22=app.apps.staging.ruumapps.net RUUM_STAGING_SMOKE_NODE22_PUBLIC=1 \
    RUUM_STAGING_SMOKE_NODE22_BODY=hello RUUM_STAGING_SMOKE_NODE22_READY=1 RUUM_APP_BUSY_WAIT="${BUSY_WAIT:-60}" RUUM_APP_RETRY_WAIT=1 bash "$STG/ops/smoke-apps.sh" 2>&1)" || RC=$?
}
smoke "200 hello"
[[ $RC == 0 && "$OUT" == *"answers 200 from its sandbox with the expected text"* && "$OUT" == *"smoke-apps: all checks passed"* && "$OUT" != *NOTE* ]] && ok "smoke-apps: an app that answers passes" || bad "smoke-apps good: $RC $OUT"
smoke "503 $(html "$over")" "503 $(html "$starting")" "200 hello"
[[ $RC == 0 && "$OUT" == *"NOTE app call: https://app.apps.staging.ruumapps.net/ has no place"* && "$OUT" == *"was asked 3 times"* && "$OUT" == *"smoke-apps: all checks passed"* ]] &&
  ok "smoke-apps: an app that waits for a place passes when it has one, and the check says so" || bad "smoke-apps waits: $RC $OUT"
BUSY_WAIT=1 smoke "503 $(html "$over")"
[[ $RC == 2 && "$OUT" == *"BLOCKED node22: app.apps.staging.ruumapps.net did not start:"*"(no place for a test app, not a check result)"* && "$OUT" == *"smoke-apps: INCOMPLETE"* && "$OUT" != *FAIL* && "$OUT" != *"all checks passed"* && "$OUT" != *"PASS node22"* ]] &&
  ok "smoke-apps: an app that never gets a place is BLOCKED with the reason, exit 2, no success line" || bad "smoke-apps no place: $RC $OUT"
smoke "502 broken"
[[ $RC == 1 && "$OUT" == *"FAIL node22: app.apps.staging.ruumapps.net answers 502"* && "$OUT" == *"smoke-apps: FAILED"* ]] && ok "smoke-apps: an app that stays broken fails" || bad "smoke-apps broken: $RC $OUT"
# Review of OPS-12 (Kimi, finding 3): a status and the expected text of a transfer that broke are no answer.
for rc in 18 28; do
  smoke "200/$rc hello"
  [[ $RC == 1 && "$OUT" == *"FAIL node22: app.apps.staging.ruumapps.net gives no whole answer"* && "$OUT" != *"answers 200"* && "$OUT" != *"all checks passed"* ]] &&
    ok "smoke-apps: an app whose answers always break off fails (curl $rc)" || bad "smoke-apps always cut $rc: $RC $OUT"
  # The calls: awake, the headers, then the page.
  smoke "200 hello" "200 hello" "200/$rc hello"
  [[ $RC == 1 && "$OUT" == *"FAIL node22: the public app app.apps.staging.ruumapps.net answers nothing whole"* && "$OUT" != *"from its sandbox"* ]] &&
    ok "smoke-apps: a page that always breaks off after the expected text fails (curl $rc)" || bad "smoke-apps page cut $rc: $RC $OUT"
  smoke "200/$rc hello" "200 hello" "200/$rc hello" "200 hello" "200/$rc hello" "200 hello"
  [[ $RC == 0 && "$OUT" == *"was asked 2 times"*"first answer: HTTP 000"* && "$OUT" == *"smoke-apps: all checks passed"* ]] &&
    ok "smoke-apps: a call that broke off once is made again (curl $rc)" || bad "smoke-apps cut once $rc: $RC $OUT"
done
[[ "$(app_say "PASS a"$'\n'"smoke-apps: all checks passed"$'\r\n'"x")" == "PASS a smoke-apps: all checks passed  x" ]] && ok "a message is one line, whatever is in it" || bad "app_say prints more than one line"

# --- status.sh --checks ------------------------------------------------------------------------
W="$TMP/stg"; mkdir -p "$W/ops"
cp "$STG/status.sh" "$W/status.sh"
cat >"$W/lib.sh" <<'EOF'
STG_HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"; STG_TUNNEL_KEY=/dev/null STG_TUNNEL_KNOWN_HOSTS=/dev/null STG_NAMES_TOFU=(A)
stg_tunnel_up() { :; }; stg_warn() { :; }; stg_secret_stream() { :; }; stg_run() { :; }
stg_on_exit() { trap "$1" EXIT; }
EOF
cat >"$W/tool.sh" <<'EOF'
#!/usr/bin/env bash
exec "$@"
EOF
for c in smoke smoke-apps report-headers-check error-log-check runtime-api-check egress-check jobs-check report-replicas-check report-edge-check; do
  cat >"$W/ops/$c.sh" <<EOF
echo "tunnel $c \${RUUM_STAGING_TUNNEL_WAIT:-none}" >>"$W/log"
echo "start $c smoke=\${RUUM_STAGING_SMOKE_NODE22:-} \${RUUM_STAGING_SMOKE_NODE22_PUBLIC:-} \${RUUM_STAGING_SMOKE_NODE22_BODY:-} rtapi=\${RUUM_RTAPI_HOST:-} caller=\${RUUM_RTAPI_CALLER_HOST:-} egress=\${RUUM_EGRESS_HOST:-},\${RUUM_EGRESS_APP_HOST:-} jobs=\${RUUM_JOBS_HOST:-}" >>"$W/log"
$([[ $c != jobs-check ]] || echo "for _ in \$(seq 1 100); do grep -q 'start egress-check' '$W/log' && break; sleep 0.1; done")
echo "end $c" >>"$W/log"
echo "$c: done"
exit 1
EOF
done
printf '%s\n' STG_SMOKE_NODE22_HOST=smoke.x STG_SMOKE_RTAPI_CALLER_HOST=caller.x STG_SMOKE_EGRESS_HOST=egress.x STG_SMOKE_JOBS_HOST=job.x >"$TMP/secrets"
: >"$W/log"; OUT="$(RUUM_SECRETS_FILE="$TMP/secrets" bash "$W/status.sh" --checks 2>&1)"; RC=$?
[[ $RC == 0 && "$(grep -c ': done$' <<<"$OUT")" == 9 ]] && ok "status.sh runs every check, also after a failed one, and prints each output once" || bad "status.sh: $RC $OUT"
[[ "$(grep -c '^tunnel .* 60$' "$W/log")" == 9 ]] && ok "every check asks for the tunnel again for a minute" || bad "the wait for the tunnel: $(grep '^tunnel' "$W/log")"
apps="$(grep -oE '[a-z]+\.x' "$W/log" | sort -u | tr '\n' ' ')"
[[ "$apps" == "caller.x egress.x job.x " ]] && ok "the checks name three apps (and the caller's API is the fourth): as many as a space may run" || bad "the checks wake: $apps"
grep -q 'start smoke-apps smoke=caller.x 1 ruum-rtdeploy-caller ' "$W/log" && grep -qF "res.end('ruum-rtdeploy-caller\\n')" "$STG/testapps/node22-caller/server.js" &&
  ok "the smoke check takes the caller, public, with the text of its page" || bad "the smoke check: $(grep 'start smoke-apps' "$W/log")"
at() { grep -n "^$1 $2" "$W/log" | cut -d: -f1; }
(($(at end jobs-check) > $(at start egress-check) && $(at end jobs-check) < $(at start report-edge-check) && $(at start jobs-check) < $(at end egress-check))) &&
  ok "the jobs check runs beside the others and has ended before the last check starts" || bad "status.sh order: $(cat "$W/log")"
(($(grep -n '^jobs-check: done' <<<"$OUT" | cut -d: -f1) == 8)) && ok "its output comes whole, before the last check's" || bad "the order of the output: $OUT"
printf 'STG_SMOKE_NODE22_HOST=smoke.x\n' >"$TMP/secrets"
: >"$W/log"; RUUM_SECRETS_FILE="$TMP/secrets" bash "$W/status.sh" --checks >/dev/null 2>&1
grep -q 'start runtime-api-check .* rtapi=smoke.x caller= ' "$W/log" && grep -q 'start egress-check .* egress=smoke.x, ' "$W/log" && grep -q 'start smoke-apps smoke= ' "$W/log" &&
  ok "without the caller the checks take the smoke app" || bad "status.sh without the caller: $(cat "$W/log")"
[[ $failed == 0 ]] && echo "app-call: all passed"
exit "$failed"
