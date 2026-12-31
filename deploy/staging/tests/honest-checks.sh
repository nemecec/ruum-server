#!/usr/bin/env bash
# Tests of card CISAFE, offline (fake kubectl, curl, openssl and htpasswd; needs jq): a check of staging that
# could not look says so and fails, the scripts that a person may run again do, and no password is an
# argument of a process:
# - ops/build-check.sh, ops/smoke.sh, ops/upgrade-talos.sh --check: no answer is no PASS;
# - ops/destroy-steps.sh: a DNS record that does not exist is none, an error of the API is an error (only the
#   list of what exists runs here, never a plan, a destroy or a sweep);
# - ops/cost-report.sh with and without a build server; the names of a deploy's Backup and Job;
# - k8s/apply.sh gives htpasswd each password on stdin.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export T="$TMP"
failed=0
ok() { printf 'ok   honest-checks: %s\n' "$*"; }
bad() { printf 'FAIL honest-checks: %s\n' "$*"; failed=1; }
B="$TMP/bin"; mkdir -p "$B"
fake() { { echo '#!/usr/bin/env bash'; cat; } >"$B/$1"; chmod +x "$B/$1"; }
# run COMMAND...: with the fakes; $out and $rc.
run() { rc=0; out="$(env PATH="$B:$PATH" "$@" 2>&1)" || rc=$?; }
tail_out() { tail -6 <<<"$out" | sed 's/^/     /'; }

echo "== ops/build-check.sh"
# The first dry run is the positive control. ANSWER: how the others are answered.
fake kubectl <<'FAKE'
cat >/dev/null
n=$(($(cat "$T/n" 2>/dev/null || echo 0) + 1)); echo "$n" >"$T/n"
[[ $n != 1 ]] || { echo "pod/ruum-b-check created (server dry run)"; exit 0; }
case "$ANSWER" in
  policy) echo "The pods \"x\" is invalid: : ValidatingAdmissionPolicy 'ruum-builds-shape' with binding 'ruum-builds-shape' denied request: no" >&2 ;;
  security) echo 'Error from server (Forbidden): pods "x" is forbidden: violates PodSecurity "restricted:latest": host namespaces' >&2 ;;
  class) echo 'Error from server (Forbidden): pods "x" is forbidden: pod rejected: RuntimeClass "runc" not found' >&2 ;;
  down) echo "The connection to the server 127.0.0.1:16443 was refused - connection refused" >&2 ;;
  rights) echo 'Error from server (Forbidden): pods is forbidden: User "x" cannot create resource "pods" in API group ""' >&2 ;;
  admits) echo created; exit 0 ;;
esac
exit 1
FAKE
bcheck() { rm -f "$TMP/n"; run env ANSWER="$1" KUBE_READ_PAUSE=0 KUBE_READ_TRIES=2 bash "$STG/ops/build-check.sh"; }
for a in "policy:admission policy" "security:pod security level" "class:no such runtime class"; do
  by="${a#*:}" a="${a%%:*}"
  bcheck $a; [[ $rc == 0 && "$(grep -c '^PASS' <<<"$out")" == 22 && "$(grep -c "^PASS ruum-builds refuses .* ($by)\$" <<<"$out")" == 21 ]] && ok "build-check: a refusal by a rule ($a) passes and is named" || { bad "build-check: a refusal by a rule ($a) (exit $rc)"; tail_out; }
done
for a in down rights; do
  bcheck $a; [[ $rc == 1 && "$(grep -c '^PASS' <<<"$out")" == 1 && "$(grep -c '^FAIL not checked' <<<"$out")" == 21 ]] && ok "build-check: an error that is no refusal ($a) is not checked" || { bad "build-check: an error that is no refusal ($a) passes (exit $rc)"; tail_out; }
done
bcheck admits; [[ $rc == 1 && "$(grep -c '^FAIL ruum-builds admits' <<<"$out")" == 21 ]] && ok "build-check: what is admitted fails" || { bad "build-check: admits (exit $rc)"; tail_out; }

echo "== ops/smoke.sh: the content host"
fake curl <<'FAKE'
[[ "$*" == *"-D -"* && "$*" == *content.example* ]] || exit 0
case "$CONTENT_ANSWER" in none) exit 6 ;; hsts) printf 'HTTP/2 404\r\nStrict-Transport-Security: max-age=1\r\n' ;; *) printf 'HTTP/2 404\r\nserver: x\r\n' ;; esac
FAKE
fake openssl <<'FAKE'
[[ "$1" == s_client ]] || { [[ "$1" != rand ]] || echo abcdef012345; exit 0; }
case "$CONTENT_ANSWER" in none) echo "connect: Connection refused" >&2; exit 1 ;; cert) printf 'CONNECTED(3)\n-----BEGIN CERTIFICATE-----\n' ;; *) printf 'CONNECTED(3)\nno peer certificate available\n'; exit 1 ;; esac
FAKE
smoke() { run env CONTENT_ANSWER="$1" RUUM_STAGING_CONTENT=content.example RUUM_SECRETS_FILE=/dev/null bash "$STG/ops/smoke.sh"; }
smoke good; grep -q '^PASS no HSTS on content.example' <<<"$out" && grep -q '^PASS no certificate for an unknown' <<<"$out" && ok "smoke: a content host that answers passes" || { bad "smoke: a good content host"; tail_out; }
smoke none; grep -q '^FAIL no answer of content.example' <<<"$out" && grep -q '^FAIL no connection to content.example' <<<"$out" && ! grep -qE '^PASS no (HSTS|certificate)' <<<"$out" && ok "smoke: a content host that does not answer fails" || { bad "smoke: a content host that does not answer passes"; tail_out; }
smoke hsts; grep -q '^FAIL HSTS on content.example' <<<"$out" && ok "smoke: HSTS on the content host fails" || bad "smoke: HSTS on the content host passes"
smoke cert; grep -q '^FAIL a certificate for the unknown host' <<<"$out" && ok "smoke: a certificate for an unknown host fails" || bad "smoke: a certificate for an unknown host passes"
rm "$B/openssl"

echo "== ops/upgrade-talos.sh --check"
fake talosctl <<'FAKE'
. "$STG_DIR/versions.env"
case "$3" in version) printf 'Client:\n\tTag: x\nServer:\n\tTag: %s\n' "$TALOS_VERSION" ;; get) for e in "schematic $TALOS_SCHEMATIC" $(sed -n 's#^ *- \(siderolabs/[a-z0-9-]*\) *$#\1_1#p' "$STG_DIR/talos/schematic.yaml"); do e="${e/_/ }"; printf '{"spec":{"metadata":{"name":"%s","version":"%s"}}}\n' "${e% *}" "${e#* }"; done ;; esac
FAKE
fake kubectl <<'FAKE'
case "$NODES" in fail) echo "Unable to connect to the server: EOF" >&2; exit 1 ;; none) ;; *) printf 'stg-1=10.20.1.11\nstg-2=10.20.1.12\n' ;; esac
FAKE
talos() { run env NODES="$1" STG_DIR="$STG" RUUM_STAGING_WORK="$TMP" bash "$STG/ops/upgrade-talos.sh" --check; }
talos good; [[ $rc == 0 && "$(grep -c ' current: ' <<<"$out")" == 2 ]] && ok "upgrade-talos --check reads every node" || { bad "upgrade-talos --check (exit $rc)"; tail_out; }
for n in fail none; do talos $n; [[ $rc != 0 ]] && ok "upgrade-talos --check without a list of the nodes fails ($n)" || bad "upgrade-talos --check passes without a node ($n)"; done

echo "== ops/destroy-steps.sh: what exists"
# Only the functions, never a step: the part of the file above plan_destroy.
sed '/^plan_destroy() {/,$d' "$STG/ops/destroy-steps.sh" >"$TMP/labelled.sh"
echo labelled >>"$TMP/labelled.sh"
fake curl <<'FAKE'
url="${!#}"; cat >/dev/null
echo "$*" >>"$T/curl-args"
case "$url" in
  */zones/*)
    code=200; [[ "$url" != *"${MISSING:-nothing}"* ]] || code=404
    [[ "$url" != *"${BROKEN:-nothing}"* ]] || code=500
    [[ $code == 200 ]] && printf '{"rrset":{"labels":{"env":"staging"}}}' || printf '{"error":{"code":"x"}}'
    printf '\n%s' "$code" ;;
  *) k="${url##*/v1/}"; printf '{"%s":[]}' "${k%%\?*}" ;;
esac
FAKE
lab() { : >"$TMP/curl-args"; run env HERE="$STG" HCLOUD_TOKEN=secret-token-value "$@" bash "$TMP/labelled.sh" destroy-plan; }
all="$(jq length "$STG/rrsets.json")"
lab MISSING=nothing; [[ $rc == 0 && "$(grep -c '^rrset ' <<<"$out")" == "$all" ]] && ok "destroy-steps lists every record that exists" || { bad "destroy-steps lists the records (exit $rc)"; tail_out; }
lab MISSING=/A; [[ $rc == 0 && "$(grep -c '^rrset ' <<<"$out")" -lt "$all" ]] && ok "destroy-steps: a record that does not exist is no error" || { bad "destroy-steps stops at a record that does not exist (exit $rc)"; tail_out; }
lab MISSING=/zones/; [[ $rc == 0 && "$out" != *rrset* ]] && ok "destroy-steps: no record at all is no error" || { bad "destroy-steps without any record (exit $rc)"; tail_out; }
lab BROKEN=/AAAA; [[ $rc != 0 && "$out" == *"HTTP 500"* ]] && ok "destroy-steps: an error of the API is an error" || { bad "destroy-steps hides an error of the API (exit $rc)"; tail_out; }
grep -q secret-token-value "$TMP/curl-args" && bad "destroy-steps gives the token as an argument" || ok "destroy-steps gives no token as an argument"

echo "== ops/cost-report.sh"
fake curl <<'FAKE'
cat >/dev/null
price='{"location":"hel1","price_monthly":{"gross":"4.0"}}'
bb='{"id":7,"name":"ruum-buildbox","server_type":{"name":"cax41"},"datacenter":{"location":{"name":"hel1"}}}'
[[ -n "${BUILDBOX:-}" ]] || bb=""
case "${!#}" in
  */pricing) echo "{\"pricing\":{\"server_types\":[{\"name\":\"s\",\"prices\":[$price]}],\"load_balancer_types\":[],\"primary_ips\":[{\"type\":\"ipv4\",\"prices\":[$price]}],\"image\":{\"price_per_gb_month\":{\"gross\":\"0.01\"}},\"volume\":{\"price_per_gb_month\":{\"gross\":\"0.05\"}}}}" ;;
  */servers) echo "{\"servers\":[{\"id\":1,\"name\":\"stg-1\",\"server_type\":{\"name\":\"s\"},\"datacenter\":{\"location\":{\"name\":\"hel1\"}}}${bb:+,$bb}]}" ;;
  */load_balancers) echo '{"load_balancers":[]}' ;;
  */primary_ips) echo '{"primary_ips":[{"type":"ipv4","name":"stg-1-v4","assignee_id":1,"location":{"name":"hel1"}},{"type":"ipv4","name":"free-v4","assignee_id":null,"location":{"name":"hel1"}},{"type":"ipv4","name":"bb-v4","assignee_id":7,"location":{"name":"hel1"}}]}' ;;
  *images*) echo '{"images":[]}' ;;
  */volumes) echo '{"volumes":[{"name":"ruum-staging-data","size":40,"server":1},{"name":"bb-disk","size":10,"server":7}]}' ;;
esac
FAKE
cost() { run env HCLOUD_TOKEN=x "$@" bash "$STG/ops/cost-report.sh"; }
cost BUILDBOX=1; [[ $rc == 0 && "$out" == *"stg-1-v4: EUR 4"* && "$out" == *"free-v4"* && "$out" != *bb-v4* && "$out" == *"ruum-staging-data (40 GB): EUR 2"* && "$out" != *bb-disk* && "$out" == *": EUR 14 of "* ]] &&
  ok "the cost report counts addresses and volumes, not those of the build server" || { bad "the cost report (exit $rc)"; tail_out; }
cost BUILDBOX=; [[ $rc == 0 && "$out" == *"stg-1-v4: EUR 4"* && "$out" == *"free-v4"* && "$out" == *"ruum-staging-data"* ]] && ok "the cost report without a build server leaves nothing out" || { bad "the cost report without a build server (exit $rc)"; tail_out; }

echo "== names of a deploy, passwords"
[[ "$(grep -cE '^ *(name="pre-deploy|job="ruum-migrate)-\$\{commit:0:12\}-\$\(date -u \+%Y%m%d%H%M%S\)"$' "$STG/ops/deploy-chart.sh")" == 2 ]] && ok "a deploy that starts again within a minute gets new names" || bad "the Backup or the Job of a deploy has the name of the minute only"
rx="$(sed -n 's/.*regexMatch "\(\^ruum-migrate[^"]*\)".*/\1/p' "$STG/charts/ruum/templates/migrate-job.yaml")"
[[ -n "$rx" && "ruum-migrate-0123456789ab-$(date -u +%Y%m%d%H%M%S)" =~ $rx && ! "ruum-migrate-0123456789ab-2026" =~ $rx ]] && ok "the chart takes that name" || bad "the chart refuses the name of the migration Job"
fake htpasswd <<'FAKE'
echo "$*" >>"$T/htpasswd-args"
read -r p; echo "${!#}:hash-of-$p"; echo
FAKE
{ sed -n '/^  registry_user() {/p' "$STG/k8s/apply.sh"; echo 'registry_user ruum-pull the-password'; } >"$TMP/user.sh"
run bash "$TMP/user.sh"
[[ "$out" == "ruum-pull:hash-of-the-password" ]] && ! grep -q the-password "$TMP/htpasswd-args" && ok "htpasswd gets the password on stdin" || { bad "htpasswd and the password"; tail_out; }
grep -nE '^[^#]*htpasswd -[a-zA-Z]*b' "$STG"/*.sh "$STG"/k8s/*.sh "$STG"/ops/*.sh && bad "a password is an argument of htpasswd" || ok "no script gives htpasswd a password as an argument"

[[ $failed == 0 ]] && echo "honest-checks tests: all passed" || echo "honest-checks tests: FAILED"
exit "$failed"
