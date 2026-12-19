#!/usr/bin/env bash
# Tests of ops/report-headers-check.sh (backlog T-242, card REPORT-4), offline with a fake curl and
# openssl: the good edge passes; a missing, doubled or wrong header, a /.ruum-report/* path that the
# web UI answers, the gateway route without frame-ancestors, the site-wide header gone, a failed request and no certificate each fail.
# Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="$HERE/../ops/report-headers-check.sh"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }
mkdir -p "$TMP/bin" "$TMP/edge"

# The fake edge: one folder per path ($TMP/edge/<name>) with `code`, `headers` and `body`.
# The fake curl reads -o, -D and the URL, writes the files and prints the status (-w).
cat >"$TMP/bin/curl" <<FAKE
#!/usr/bin/env bash
out="" hdr="" url=""
while [[ \$# -gt 0 ]]; do
  case "\$1" in
    -o) out="\$2"; shift 2 ;;
    -D) hdr="\$2"; shift 2 ;;
    -w | --max-time) shift 2 ;;
    -*) shift ;;
    *) url="\$1"; shift ;;
  esac
done
echo "\$url" >>"$TMP/calls"
path="/\${url#https://*/}"
[[ "\$url" == https://*/* ]] || path=/
name="\$(printf '%s' "\$path" | tr '/.' '__')"
d="$TMP/edge/\$name"
[[ -f "\$d/code" ]] || { echo "curl: (7) no edge for \$path" >&2; exit 7; }
[[ "\$(cat "\$d/code")" == fail ]] && { echo "curl: (28) timed out" >&2; exit 28; }
cp "\$d/headers" "\$hdr"
cp "\$d/body" "\$out"
printf '%s' "\$(cat "\$d/code")"
FAKE
cat >"$TMP/bin/openssl" <<FAKE
#!/usr/bin/env bash
if [[ "\$1" == x509 ]]; then cat "$TMP/issuer"; else echo "-----BEGIN CERTIFICATE-----"; fi
FAKE
chmod +x "$TMP/bin/curl" "$TMP/bin/openssl"

# answer <path> <code> <body> <header lines...>
answer() {
  local p="$1" c="$2" b="$3" name
  shift 3
  name="$(printf '%s' "$p" | tr '/.' '__')"
  mkdir -p "$TMP/edge/$name"
  printf '%s' "$c" >"$TMP/edge/$name/code"
  printf '%s' "$b" >"$TMP/edge/$name/body"
  { printf 'HTTP/2 %s\r\n' "$c"; for h in "$@"; do printf '%s\r\n' "$h"; done; printf '\r\n'; } >"$TMP/edge/$name/headers"
}
PAGE=("content-type: text/html; charset=utf-8" "referrer-policy: no-referrer" "content-security-policy: frame-ancestors 'none'" "x-content-type-options: nosniff")
good() {
  rm -rf "$TMP/edge" && mkdir -p "$TMP/edge"
  echo "issuer=C = US, O = Let's Encrypt, CN = R11" >"$TMP/issuer"
  for p in /report /report/callback /r; do answer "$p" 200 '<!doctype html>' "${PAGE[@]}"; done
  answer /.ruum-report/v1/preview 401 '{"error":{"code":"unauthenticated","message":"There is no report session."}}' \
    "content-type: application/json" "cache-control: no-store" "Referrer-Policy: no-referrer" \
    "content-security-policy: frame-ancestors 'none'"
  answer /healthz 200 ok "content-type: text/plain" "referrer-policy: strict-origin-when-cross-origin"
  answer / 200 '<!doctype html>' "content-type: text/html" "referrer-policy: strict-origin-when-cross-origin"
}
run() { rc=0; : >"$TMP/calls"; out="$(PATH="$TMP/bin:$PATH" bash "$CHECK" 2>&1)" || rc=$?; }
has() { [[ "$out" == *"$1"* ]] && ok "report-headers: $2" || bad "report-headers: $2: $out"; }
fails() { [[ $rc == 1 ]] && has "$1" "$2" || bad "report-headers: $2: exit $rc: $out"; }

good
run
[[ $rc == 0 ]] && has "report headers: all checks passed" "a good edge passes" || bad "report-headers: a good edge: exit $rc: $out"
has "PASS /r: Content-Security-Policy: frame-ancestors 'none'" "the receipt page's frame-ancestors is checked"
has "PASS /.ruum-report/v1/preview: Content-Security-Policy: frame-ancestors 'none'" "the gateway route's frame-ancestors is checked"
has "PASS /.ruum-report/v1/preview: the app gateway answers (401, a JSON error)" "the gateway route is checked by its answer"
has "PASS /healthz (the site-wide header): Referrer-Policy: strict-origin-when-cross-origin" "the site-wide header is checked on the API"
[[ "$(grep -c '^https://staging.ruum.space/' "$TMP/calls")" == 6 ]] && ok "report-headers: six GETs on the public host, nothing else" || bad "report-headers: calls: $(cat "$TMP/calls")"
[[ "$out" != *FAIL* ]] || bad "report-headers: a FAIL line on a good edge"

good
answer /r 200 '<!doctype html>' "content-type: text/html" "referrer-policy: no-referrer"
run
fails "FAIL /r: no Content-Security-Policy header" "a receipt page without frame-ancestors fails"

good
answer /report/callback 200 '<!doctype html>' "content-type: text/html" "referrer-policy: no-referrer" "referrer-policy: strict-origin-when-cross-origin" "content-security-policy: frame-ancestors 'none'"
run
fails "FAIL /report/callback: Referrer-Policy is 'no-referrer|strict-origin-when-cross-origin' (want 'no-referrer' once)" "a doubled Referrer-Policy fails"

good
answer /report 200 '<!doctype html>' "content-type: text/html" "referrer-policy: strict-origin-when-cross-origin" "content-security-policy: frame-ancestors 'none'"
run
fails "FAIL /report: Referrer-Policy is 'strict-origin-when-cross-origin'" "the site-wide value on the report page fails"

good
answer /.ruum-report/v1/preview 200 '<!doctype html>' "content-type: text/html" "referrer-policy: strict-origin-when-cross-origin"
run
fails "not a JSON error of the app gateway" "a /.ruum-report path answered by the web UI fails"
has "FAIL /.ruum-report/v1/preview: no Cache-Control header" "the gateway's no-store is checked"

good
answer /.ruum-report/v1/preview 401 '{"error":{"code":"unauthenticated"}}' "content-type: application/json" "cache-control: no-store" "referrer-policy: strict-origin-when-cross-origin"
run
fails "FAIL /.ruum-report/v1/preview: Referrer-Policy is 'strict-origin-when-cross-origin'" "the edge's value over the gateway's fails"

good
answer /.ruum-report/v1/preview 401 '{"error":{"code":"unauthenticated"}}' "content-type: application/json" "cache-control: no-store" "referrer-policy: no-referrer"
run
fails "FAIL /.ruum-report/v1/preview: no Content-Security-Policy header" "the gateway route without frame-ancestors fails"

good
answer /healthz 200 ok "content-type: text/plain"
run
fails "FAIL /healthz (the site-wide header): no Referrer-Policy header" "an API path without the site-wide header fails"

good
answer /r fail '' ""
run
fails "FAIL /r answers 000" "a failed request fails"

good
answer /report 502 'bad gateway' "content-type: text/plain"
run
fails "FAIL /report answers 502" "an error status fails"

good
: >"$TMP/issuer"
run
fails "FAIL report headers: no certificate on staging.ruum.space" "no certificate fails at once"
[[ ! -s "$TMP/calls" ]] && ok "report-headers: no request without a certificate" || bad "report-headers: requests without a certificate"

good
echo "issuer=C = US, O = (STAGING) Let's Encrypt, CN = (STAGING) False Fennel E6" >"$TMP/issuer"
run
[[ $rc == 0 ]] && ok "report-headers: the Let's Encrypt staging CA passes (with -k)" || bad "report-headers: staging CA: exit $rc: $out"

good
answer /r 200 '<!doctype html>' "content-type: text/html" $'referrer-policy: no-referrer\033[31m' "content-security-policy: frame-ancestors 'none'"
run
[[ $rc == 1 && "$out" != *$'\033'* ]] && ok "report-headers: a header value with an escape sequence fails and is not printed raw" || bad "report-headers: escape: exit $rc"

good
answer /.ruum-report/v1/preview 200 '<!doctype html>' $'content-type: text/html\033]0;owned\007' "referrer-policy: no-referrer" "cache-control: no-store"
run
[[ $rc == 1 && "$out" != *$'\033'* && "$out" != *$'\007'* ]] && ok "report-headers: a Content-Type with an escape sequence is not printed raw" || bad "report-headers: escape in Content-Type: exit $rc"

[[ $failed == 0 ]] && echo "report-headers: all tests passed"
exit "$failed"
