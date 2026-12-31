#!/usr/bin/env bash
# Tests of card OPS-9, offline (fake kubectl and curl; needs jq and openssl):
# - ops/secret-readers.sh: a changed Secret or CA restarts exactly what reads it, once; an unfinished
#   restart is done again; the checks of status.sh (the CA's end, a copy that differs, old pods);
# - ops/zitadel-bootstrap.sh: renew, renew-if-due, the alarm of check, a refused provider update;
# - ops/restore-test.sh: passes only when the marker, the migrations, the counts, the journal content
#   and the blob copy all agree, and records only then;
# - the workflows: every action pinned by commit, no cache in the workflow that signs images.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
ROOT="$(cd "$STG/../.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

# --- ops/secret-readers.sh -------------------------------------------------------------------
K="$TMP/cluster"
k() {
  local ns="$2" verb="$3" f
  case "$verb $4" in
    "get secret")
      f="$K/sec-$ns-$5"
      [[ ! -e "$K/fail-secret" ]] || return 1
      if [[ "$*" == *'.data.'* ]]; then [[ ! -e "$f.crt" ]] || base64 <"$f.crt" | tr -d '\n'; return 0; fi
      [[ ! -e "$f" ]] || cat "$f" ;;
    "get deployment")
      f="$K/dep-$ns-$5"
      [[ ! -e "$f" ]] || jq -c --arg r "$(cat "$K/rec-$ns-$5" 2>/dev/null)" '.metadata.annotations = (if $r == "" then null else {"ruum.space/read-secrets": $r} end)' "$f" ;;
    "rollout restart") echo "$ns/${5#deployment/}" >>"$K/events" ;;
    "rollout status") [[ ! -e "$K/fail-status" ]] ;;
    "annotate deployment/"*) printf '%s' "${6#ruum.space/read-secrets=}" >"$K/rec-$ns-${4#deployment/}" ;;
    *) echo "fake k: $*" >&2; return 1 ;;
  esac
}
log() { :; }
die() { echo "$*" >&2; exit 1; }
# shellcheck source=../ops/secret-readers.sh
. "$STG/ops/secret-readers.sh"
dep() { # dep <namespace> <name> <pod spec>
  jq -nc --argjson s "$3" '{metadata: {}, spec: {template: {spec: $s}}}' >"$K/dep-$1-$2"
}
sec() { printf '%s|%s' "$3" "${4:-}" >"$K/sec-$1-$2"; } # sec <namespace> <name> <uid/version> [managed-by]
reset() {
  rm -rf "$K"; mkdir -p "$K"; : >"$K/events"
  dep authz spicedb '{"containers":[{"env":[{"name":"A","valueFrom":{"secretKeyRef":{"name":"spicedb","key":"x"}}}]}],"volumes":[{"name":"pg-ca","secret":{"secretName":"pg-ca"}}]}'
  dep auth zitadel '{"containers":[{"env":[{"name":"A","valueFrom":{"secretKeyRef":{"name":"zitadel-db","key":"dsn"}}}]}],"volumes":[{"name":"c","secret":{"secretName":"pg-ca"}},{"name":"h","secret":{"secretName":"zitadel-chart"}}]}'
  dep ruum ruum-server '{"containers":[{"envFrom":[{"secretRef":{"name":"ruum-server-env"}}]}],"volumes":[{"name":"p","projected":{"sources":[{"secret":{"name":"in-a-projection"}}]}},{"name":"o","secret":{"secretName":"not-there","optional":true}}]}'
  sec authz spicedb u1/1; sec authz pg-ca u2/1; sec auth pg-ca u3/1; sec auth zitadel-db u4/1; sec auth zitadel-chart u5/1 Helm
  sec ruum ruum-server-env u6/1; sec ruum in-a-projection u7/1
}
restart() { ( ruum_restart_secret_readers ) >"$TMP/out" 2>&1; }
events() { tr '\n' ' ' <"$K/events"; }

reset
restart && [[ "$(events)" == "auth/zitadel authz/spicedb ruum/ruum-server " ]] && : >"$K/events" && restart && [[ -z "$(events)" ]] &&
  ok "secret readers: no record yet restarts each once; the same Secrets restart nothing" || bad "secret readers: first runs: $(events)$(cat "$TMP/out")"
[[ "$(cat "$K/rec-ruum-ruum-server")" == "in-a-projection=u7/1 not-there=absent ruum-server-env=u6/1" && "$(cat "$K/rec-auth-zitadel")" == "pg-ca=u3/1 zitadel-db=u4/1" ]] &&
  ok "secret readers: envFrom, projections and absent Secrets count, a Secret of Helm does not" || bad "secret readers: records: $(cat "$K"/rec-*)"
sec authz pg-ca u2/2; sec auth pg-ca u3/2
restart && [[ "$(events)" == "auth/zitadel authz/spicedb " ]] && ok "secret readers: a changed CA restarts Zitadel and SpiceDB, not ruum-server" || bad "secret readers: a changed CA: $(events)"
: >"$K/events"; sec ruum ruum-server-env u6/2
restart && [[ "$(events)" == "ruum/ruum-server " ]] && ok "secret readers: a changed setting of ruum-server restarts only ruum-server" || bad "secret readers: ruum-server: $(events)"
: >"$K/events"; sec authz spicedb u1/2; touch "$K/fail-status"
restart && r1=0 || r1=1
rm "$K/fail-status"
restart && r2=0 || r2=1
[[ "$r1$r2" == 10 && "$(events)" == "authz/spicedb authz/spicedb " ]] && ok "secret readers: a restart that did not finish stops the step and is done again" || bad "secret readers: an unfinished restart ($r1$r2): $(events)"
: >"$K/events"; sec authz spicedb u1/3; touch "$K/fail-secret"
restart && r1=0 || r1=1
[[ "$r1" == 1 && -z "$(events)" ]] && ok "secret readers: a Secret that cannot be read stops the step, no restart" || bad "secret readers: an unreadable Secret ($r1): $(events)"
reset; rm "$K"/dep-*
restart && [[ -z "$(events)" ]] && ok "secret readers: no Deployment yet, no restart" || bad "secret readers: a fresh cluster: $(events)"
reset; echo 'not json' >"$K/dep-authz-spicedb"
restart && bad "secret readers: a Deployment that is not JSON passes" || ok "secret readers: a Deployment that cannot be read stops the step"

reset; restart
out="$(ruum_check_secret_readers)" && [[ "$out" == PASS:* ]] && ok "status: every deployment runs with its Secrets" || bad "status: $out"
sec authz pg-ca u2/9
out="$(ruum_check_secret_readers)" && r1=0 || r1=1
[[ "$r1" == 1 && "$out" == *"FAIL: deployment authz/spicedb runs with an older Secret authz/pg-ca"* && "$out" != *PASS* ]] && ok "status: pods with an older CA FAIL" || bad "status: old pods ($r1): $out"
reset
out="$(ruum_check_secret_readers)" && r1=0 || r1=1
[[ "$r1" == 0 && "$(grep -c '^NOTE: .* has no record' <<<"$out")" == 3 && "$out" != *FAIL* ]] && ok "status: a deployment that was made after the platform step is a NOTE" || bad "status: no record ($r1): $out"
# ruum-runtime-api names no Secret: no restart, no record, no FAIL that would stop each release.
reset; rm "$K"/dep-*; dep ruum ruum-runtime-api '{"containers":[{"env":[{"name":"A","value":"b"}]}],"volumes":[{"name":"keys","configMap":{"name":"jwks"}}]}'
restart && out="$(ruum_check_secret_readers)" && r1=0 || r1=1
[[ "$r1" == 0 && -z "$(events)" && "$out" == PASS:* ]] && ok "secret readers: a deployment without a Secret is left alone and passes" || bad "secret readers: a deployment without a Secret ($r1): $(events) $out"
reset; restart; echo 'not json' >"$K/dep-authz-spicedb"
ruum_check_secret_readers >/dev/null 2>&1 && bad "status: a deployment that cannot be read passes" || ok "status: a deployment that cannot be read FAILs"
# Every Deployment of the charts that names a Secret is in the list.
missing="$(for f in "$STG"/charts/*/templates/*.yaml; do
  awk '/^---/ { if (d && s) print n "/" d; d = s = n = "" } /^kind: Deployment/ { d = "?" } /^  name: / && d == "?" { d = $2 } /^  namespace: / && !n { n = $2 } /secretName: |secretKeyRef: |secretRef: / && !/^ *#/ { s = 1 } END { if (d && s) print n "/" d }' "$f"
done | sort -u)"
[[ "$(wc -l <<<"$missing" | tr -d ' ')" -ge 5 ]] || bad "secret readers: the charts were not read: $missing"
for f in $missing; do [[ " ${RUUM_SECRET_READERS[*]} " == *" $f "* ]] || bad "secret readers: $f reads a Secret and is not in the list"; done
reset

cert() { # cert <file> <days>
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days "$2" -subj /CN=test-ca -keyout /dev/null -out "$1" 2>/dev/null
}
cert "$TMP/ca60" 60; cert "$TMP/ca10" 10
cas() { local ns; for ns in data authz auth ruum; do cp "$1" "$K/sec-$ns-pg-ca.crt"; done; cp "$TMP/ca60" "$K/sec-data-pg-server.crt"; }
cas "$TMP/ca60"
out="$(ruum_check_pg_ca)" && [[ "$out" == PASS:* ]] && ok "status: a CA with 60 days left passes" || bad "status: a good CA: $out"
cas "$TMP/ca10"
out="$(ruum_check_pg_ca)" && r1=0 || r1=1
[[ "$r1" == 1 && "$(grep -c 'in less than 14 days' <<<"$out")" == 4 && "$out" != *PASS* ]] && ok "status: a CA with 10 days left FAILs (alarm at 14 days)" || bad "status: an ending CA ($r1): $out"
cas "$TMP/ca60"; cert "$K/sec-authz-pg-ca.crt" 60
out="$(ruum_check_pg_ca)" && r1=0 || r1=1
[[ "$r1" == 1 && "$out" == *"FAIL: authz/pg-ca is not the CA of data/pg-ca"* ]] && ok "status: a copy that is not the CA of the cluster FAILs" || bad "status: another CA ($r1): $out"
cas "$TMP/ca60"; rm "$K/sec-auth-pg-ca.crt"
out="$(ruum_check_pg_ca)" && r1=0 || r1=1
[[ "$r1" == 1 && "$out" == *"FAIL: cannot read the CA in Secret auth/pg-ca"* ]] && ok "status: a CA that cannot be read FAILs" || bad "status: no CA ($r1): $out"
cas "$TMP/ca60"; cp "$TMP/ca10" "$K/sec-data-pg-server.crt"
ruum_check_pg_ca >/dev/null && bad "status: an ending server certificate passes" || ok "status: a server certificate with 10 days left FAILs"
unset -f k log die

ap="$STG/k8s/apply.sh"
line_of() { grep -nF -- "$1" "$ap" | tail -n 1 | cut -d: -f1; }
l1="$(line_of 'log "secret $ns/pg-ca (CNPG CA)"')" l2="$(line_of '| secret ruum ruum-registry-sweep')" l3="$(grep -nx 'ruum_restart_secret_readers' "$ap" | cut -d: -f1)"
l4="$(grep -nx 'helmfile --file "$HERE/helmfile.yaml.gotmpl" --selector name=zitadel sync' "$ap" | cut -d: -f1)" l5="$(line_of 'zitadel-bootstrap.sh" renew-if-due')"
[[ -n "$l1" && -n "$l2" && -n "$l3" && -n "$l4" && -n "$l5" ]] && (( l1 < l3 && l2 < l3 && l3 < l4 && l4 < l5 )) &&
  ok "apply.sh restarts the readers after the last Secret and before the charts, then renews Zitadel's token" || bad "apply.sh: the order ($l1 $l2 $l3 $l4 $l5)"
# Card OPS-12: the passes of the helmfile together install every release, each once.
in_file="$(sed -nE 's/^  - name: ([a-z0-9-]+)$/\1/p' <(sed -n '/^releases:/,$p' "$STG/k8s/helmfile.yaml.gotmpl") | sort)"
in_passes="$(sed -e ':a' -e '/\\$/N; s/\\\n//; ta' "$ap" | grep '^helmfile ' | grep -oE -- '--selector name=[a-z0-9-]+' | sed 's/.*=//' | sort)"
[[ "$(wc -l <<<"$in_file")" -ge 5 && "$in_file" == "$in_passes" && "$(grep -c '^helmfile ' "$ap")" == "$(sed -e ':a' -e '/\\$/N; s/\\\n//; ta' "$ap" | grep '^helmfile ' | grep -c -- '--selector')" ]] &&
  ok "apply.sh installs every release of the helmfile once" || bad "apply.sh: the passes install '$(tr '\n' ' ' <<<"$in_passes")', the helmfile has '$(tr '\n' ' ' <<<"$in_file")'"
grep -qE '^    EXPIRING_CHECK_THRESHOLD: "30"$' "$STG/k8s/values/cnpg.yaml" &&
  ok "the operator renews its CA 30 days before the end, before the alarm at 14 days" || bad "k8s/values/cnpg.yaml: the renewal is not before the alarm"
# release.sh relies on the exit status of the Zitadel check, the last command of status-steps.sh.
[[ "$(grep -v '^ *#' "$STG/ops/status-steps.sh" | tail -n 2 | head -n 1)" == '  bash "$HERE/zitadel-bootstrap.sh" check 2>&1 | sed '* ]] && grep -qF 'ruum_check_pg_ca; ruum_check_secret_readers;' "$STG/ops/status-steps.sh" &&
  ok "status-steps.sh runs the new checks, and the Zitadel check stays its last command" || bad "status-steps.sh: the Zitadel check is not its last command, or the new checks are missing"

# --- ops/zitadel-bootstrap.sh ----------------------------------------------------------------
Z="$TMP/zitadel"; mkdir -p "$TMP/zbin"
cat >"$TMP/zbin/kubectl" <<'FAKE'
#!/usr/bin/env bash
case "$*" in
  *port-forward*) exec sleep 60 ;;
  *"get secret iam-admin-pat"*resourceVersion*) cat "$Z/version" ;;
  *"get secret iam-admin-pat"*) base64 <"$Z/secret" | tr -d '\n' ;;
  *"patch secret iam-admin-pat"*) in="$(cat)"; [[ ! -e "$Z/fail-patch" ]] || exit 1
    [[ "$(jq -r .metadata.resourceVersion <<<"$in")" == "$(cat "$Z/version")" ]] || { echo Conflict >&2; exit 1; }
    jq -j '.data.pat | @base64d' <<<"$in" >"$Z/secret"; echo "patch" >>"$Z/events" ;;
  *"get secret ruum-oidc"*idp-google*) printf 5 | base64 ;;
  *"get secret ruum-oidc"*idp-microsoft*) printf 6 | base64 ;;
  *"get secret zitadel-smtp"*) printf project | base64 ;;
  *) echo "fake kubectl: $*" >&2; exit 1 ;;
esac
FAKE
cat >"$TMP/zbin/curl" <<'FAKE'
#!/usr/bin/env bash
method=GET url="" auth="" body="" code=0 prev=""
for a in "$@"; do
  case "$prev" in -X) method="$a" ;; -H) [[ "$a" != @* ]] || auth="$(sed 's/^Authorization: Bearer //' "${a#@}")" ;; -w) code=1 ;; --data-binary) body="$(cat)" ;; esac
  [[ "$a" != http://* ]] || url="/${a#http://*/}"
  prev="$a"
done
[[ "$url" != /debug/healthz ]] || exit 0
# tokens: "<token> <id> <end>" per line. A token that is not there, or has ended, is a 401.
end="$(awk -v t="$auth" '$1 == t { print $3 }' "$Z/tokens")"
[[ -n "$end" && "$end" -gt "$(date -u +%s)" ]] || { echo "curl: (22) 401" >&2; exit 22; }
case "$method $url" in
  "GET /auth/v1/users/me") [[ ! -e "$Z/fail-new" || "$auth" != tok-9 ]] || exit 22; echo '{"user":{"id":"77"}}' ;;
  "POST /management/v1/users/77/pats/_search")
    jq -Rn '{result: [inputs | split(" ") | {id: .[1], expirationDate: (.[2] | tonumber | todate | sub("Z$"; ".123456Z"))}]}' "$Z/tokens" ;;
  "POST /management/v1/users/77/pats")
    # Another run at the same time: it made tok-5, and (other-wrote) it already wrote the Secret.
    [[ ! -e "$Z/other" ]] || echo "tok-5 5 $(( $(date -u +%s) + 7776000 ))" >>"$Z/tokens"
    [[ ! -e "$Z/other-wrote" ]] || { printf tok-5 >"$Z/secret"; echo 2 >"$Z/version"; }
    echo "tok-9 9 $(jq -r '.expirationDate | fromdateiso8601' <<<"$body")" >>"$Z/tokens"; echo "make" >>"$Z/events"; echo '{"tokenId":"9","token":"tok-9"}' ;;
  "DELETE /management/v1/users/77/pats/"*)
    grep -v " ${url##*/} " "$Z/tokens" >"$Z/t2"; mv "$Z/t2" "$Z/tokens"; echo "remove ${url##*/}" >>"$Z/events" ;;
  "PUT /admin/v1/idps/google/5") cat "$Z/put-answer" ;;
  "GET /admin/v1/policies/login") echo '{"policy":{"allowExternalIdp":true}}' ;;
  "POST /admin/v1/idps/templates/_search")
    jq -c '(.queries[0].idpNameQuery.name // "") as $n | {result: [{id: "5", name: "Google"}, {id: "6", name: "Microsoft"} | select($n == "" or .name == $n)]}' <<<"$body" ;;
  "POST /admin/v1/email/_search")
    echo '{"result":[{"state":"EMAIL_PROVIDER_ACTIVE","smtp":{"host":"smtp.tem.scaleway.com:587","tls":true,"senderAddress":"no-reply@notify.staging.ruum.space","senderName":"Ruum (staging)","user":"project","plain":{}}}]}' ;;
  "POST /management/v1/users/_search") echo '{}' ;;
  *) echo "fake curl: $method $url" >&2; exit 22 ;;
esac
[[ $code == 0 ]] || printf '\n%s' "$(cat "$Z/put-status")"
FAKE
chmod +x "$TMP/zbin/kubectl" "$TMP/zbin/curl"
zreset() { # zreset <days left>
  rm -rf "$Z"; mkdir -p "$Z"; : >"$Z/events"; printf tok-1 >"$Z/secret"; echo 1 >"$Z/version"
  echo "tok-1 1 $(( $(date -u +%s) + $1 * 86400 + 600 ))" >"$Z/tokens"
}
zb() { Z="$Z" PATH="$TMP/zbin:$PATH" PAT_CHECK_TRIES=2 PAT_CHECK_PAUSE=0 bash "$STG/ops/zitadel-bootstrap.sh" "$@" >"$TMP/zout" 2>&1; }
zev() { tr '\n' ';' <"$Z/events"; }
zreset 20
zb renew && [[ "$(cat "$Z/secret")" == tok-9 && "$(zev)" == "make;patch;remove 1;" && "$(cut -d' ' -f1 "$Z/tokens")" == tok-9 ]] &&
  days=$(( ($(cut -d' ' -f3 "$Z/tokens") - $(date -u +%s)) / 86400 )) && (( days >= 89 && days <= 90 )) &&
  ok "zitadel: renew makes a token for 90 days, writes it, then removes the old one" || bad "zitadel: renew: $(zev) $(cat "$TMP/zout")"
grep -q 'tok-' "$TMP/zout" && bad "zitadel: renew prints a token" || ok "zitadel: renew prints no token"
zreset 20; touch "$Z/fail-new"
zb renew && r1=0 || r1=1
[[ "$r1" == 1 && "$(cat "$Z/secret")" == tok-1 && "$(zev)" == "make;" ]] && ok "zitadel: a new token that does not work changes no Secret and removes nothing" || bad "zitadel: a broken new token ($r1): $(zev)"
zreset 20; touch "$Z/fail-patch"
zb renew && r1=0 || r1=1
[[ "$r1" == 1 && "$(cat "$Z/secret")" == tok-1 && "$(zev)" == "make;" ]] && grep -q '^tok-1 ' "$Z/tokens" && ok "zitadel: when the Secret cannot be written the old token stays" || bad "zitadel: a failed write ($r1): $(zev)"
zreset 20; touch "$Z/other" "$Z/other-wrote"
zb renew && r1=0 || r1=1
[[ "$r1" == 1 && "$(cat "$Z/secret")" == tok-5 && "$(zev)" == "make;" ]] && grep -q '^tok-5 ' "$Z/tokens" &&
  ok "zitadel: a renewal that another run overtook writes nothing and removes nothing" || bad "zitadel: two renewals, the second write ($r1): $(cat "$Z/secret") $(zev)"
zreset 20; touch "$Z/other"
zb renew && [[ "$(cat "$Z/secret")" == tok-9 && "$(zev)" == "make;patch;remove 1;" ]] && grep -q '^tok-5 ' "$Z/tokens" &&
  ok "zitadel: a renewal does not remove the token that another run just made" || bad "zitadel: two renewals, the first write: $(zev) $(cat "$TMP/zout")"
zreset 60
zb renew-if-due && [[ -z "$(zev)" ]] && zreset 40 && zb renew-if-due && [[ "$(zev)" == "make;patch;remove 1;" ]] &&
  ok "zitadel: renew-if-due does nothing with 60 days left and renews with 40" || bad "zitadel: renew-if-due: $(zev) $(cat "$TMP/zout")"
zreset 60
zb check && grep -q 'machine PAT: ends in 60 days' "$TMP/zout" && ok "zitadel: check passes with 60 days left" || bad "zitadel: check: $(cat "$TMP/zout")"
zreset 20
zb check && r1=0 || r1=1
[[ "$r1" == 1 ]] && grep -q "^FAIL: the machine user's PAT ends in 20 days" "$TMP/zout" && ok "zitadel: check FAILs with 20 days left" || bad "zitadel: check with 20 days ($r1): $(cat "$TMP/zout")"
zreset -1
zb check && bad "zitadel: check passes with an ended token" || ok "zitadel: check fails with an ended token"

awk '/^zapi_change\(\) \{/ { on = 1 } on { print } on && /^\}/ { exit }' "$STG/ops/zitadel-bootstrap.sh" >"$TMP/zapi-change.sh"
change() { # change <status> <answer>: the exit status of zapi_change
  zreset 60; printf '%s' "$1" >"$Z/put-status"; printf '%s' "$2" >"$Z/put-answer"; mkdir -p "$Z/h"; echo 'Authorization: Bearer tok-1' >"$Z/h/auth"
  ( export Z PATH="$TMP/zbin:$PATH" PORT=1 HOST=h HDR="$Z/h"; . "$TMP/zapi-change.sh"; echo '{"clientSecret":"s"}' | zapi_change PUT /admin/v1/idps/google/5 ) >"$TMP/zout" 2>&1
}
change 200 '{"details":{}}' && r1=0 || r1=1
change 400 '{"code":9,"message":"IDP Configuration has not been changed (X-1)"}' && r2=0 || r2=1
change 400 '{"code":3,"message":"invalid argument"}' && r3=0 || r3=1
change 500 '{"code":13,"message":"internal"}' && r4=0 || r4=1
[[ "$r1$r2$r3$r4" == 0011 ]] && grep -q 'HTTP 500, code 13' "$TMP/zout" && ok "zitadel: a refused provider update is an error; 'not been changed' is not" || bad "zitadel: provider updates ($r1$r2$r3$r4): $(cat "$TMP/zout")"
grep -qF 'zapi_change PUT "/admin/v1/idps/$kind/$id" ||' "$STG/ops/zitadel-bootstrap.sh" && ok "zitadel: upsert_idp stops on a refused update" || bad "zitadel: upsert_idp hides a refused update"

# --- ops/restore-test.sh ---------------------------------------------------------------------
RT="$TMP/restore"; mkdir -p "$TMP/rbin"
cat >"$TMP/rbin/kubectl" <<'FAKE'
#!/usr/bin/env bash
all="$*" sql="${*: -1}"
answer() { if [[ -e "$RT/$1" ]]; then cat "$RT/$1"; else printf '%s\n' "$2"; fi; } # answer <file> <default>
case "$all" in
  *" exec "*)
    side=live; [[ "$all" != *" exec pg-restore-1 "* ]] || side=restored
    case "$sql" in
      *"insert into ruum_ops.restore_marker"*) sed -n "s/.*values ('\([0-9a-f]*\)').*/\1/p" <<<"$sql" >"$RT/marker" ;;
      "select id from ruum_ops"*) answer restored-marker "$(cat "$RT/marker")" ;;
      *pg_switch_wal*) echo 000000010000000000000010 ;;
      *last_archived_wal*) echo '000000010000000000000010|0|' ;;
      *failed_count*) echo 0 ;;
      *_sqlx_migrations*) answer "$side-migrations" '1:true,2:true' ;;
      *"md5("*) answer "$side-digest" '50:0123456789abcdef0123456789abcdef' ;;
      *"from chunks where"*) answer chunks "$(for i in 1 2 3 4 5; do echo "11111111-1111-7111-8111-111111111111/ab/ab$(printf '%062d' "$i")"; done)" ;;
      "select count(*) from "*) [[ ! -e "$RT/no-${sql##* }-$side" ]] || { echo "does not exist" >&2; exit 1; }
        answer "$side-count-${sql##* }" 1000 ;;
      *) echo "fake psql: $sql" >&2; exit 1 ;;
    esac ;;
  *serverName*) printf pg-202611121158 ;;
  *imageName*) printf example/postgres:17 ;;
  *"cluster pg-restore --ignore-not-found -o name"*) answer leftover "" | tr -d '\n' ;;
  *"cluster pg-restore"*currentPrimary*) printf pg-restore-1 ;;
  *currentPrimary*) printf pg-1 ;;
  *ContinuousArchiving*) printf True ;;
  *" wait "*pg-restore*) [[ ! -e "$RT/not-ready" ]] ;;
  *" wait "*) : ;;
  *"get cronjob blob-copy"*) echo '{"spec":{"jobTemplate":{"spec":{"backoffLimit":2,"template":{"spec":{"containers":[{"name":"rclone","args":["exec rclone copy hetzner:ruum-staging-blobs-x secure: --checksum"],"env":[{"name":"HOME","value":"/tmp"}]}]}}}}}}' ;;
  "-n data create -f -"*) kind="$(sed -n 's/^kind: //p')"
    if [[ "$kind" == Lease && -e "$RT/busy" ]]; then echo 'Error from server (AlreadyExists): error when creating "STDIN": leases.coordination.k8s.io "pg-restore-test" already exists' >&2; exit 1; fi
    if [[ "$kind" == Lease && -e "$RT/no-right" ]]; then echo 'Error from server (Forbidden): leases.coordination.k8s.io is forbidden' >&2; exit 1; fi
    echo "$kind" >>"$RT/created" ;;
  *"get lease"*) printf '2026-12-31T00:00:00.000000Z' ;;
  *"-n ops create -f -"*) cat >"$RT/job.json" ;;
  *"-n ops get job"*) printf '{"status":{"conditions":[{"type":"%s","status":"True"}]}}' "$(answer job-state Complete)" ;;
  *"-n ops logs"*) answer job-log 'chunks compared: 5' ;;
  *"create configmap restore-test"*) echo recorded >"$RT/recorded"; echo '{}' ;;
  *"apply -f -"*) cat >/dev/null ;;
  *" delete "*) echo "$all" >>"$RT/deleted" ;;
  *) echo "fake kubectl: $all" >&2; exit 1 ;;
esac
FAKE
chmod +x "$TMP/rbin/kubectl"
rtest() { # rtest <description> <0 or a text of the failure> [<file> <content>]...: one run
  local what="$1" want="$2" rc=0
  shift 2
  rm -rf "$RT"; mkdir -p "$RT"
  while [[ $# -gt 0 ]]; do printf '%s\n' "$2" >"$RT/$1"; shift 2; done
  env RT="$RT" PATH="$TMP/rbin:$PATH" RESTORE_TEST_PAUSE=0 RUUM_STAGING_WORK="$RT" bash "$STG/ops/restore-test.sh" >"$RT/out" 2>&1 || rc=$?
  if [[ "$want" == 0 ]]; then
    [[ $rc == 0 && -e "$RT/recorded" ]] && grep -q '^restore test: passed' "$RT/out" && ok "restore test: $what" || { bad "restore test: $what (exit $rc)"; tail -5 "$RT/out"; }
  else
    [[ $rc != 0 && ! -e "$RT/recorded" ]] && grep -qF -- "$want" "$RT/out" && ! grep -q 'restore test: passed' "$RT/out" && ok "restore test: $what" || { bad "restore test: $what (exit $rc)"; tail -5 "$RT/out"; }
  fi
}
rtest "passes and records when everything agrees" 0
grep -qE 'delete cluster -l ruum.space/restore-run=[0-9a-f]{16} ' "$RT/deleted" && ok "restore test: deletes the temporary cluster" || bad "restore test: leaves pg-restore"
jq -e '.kind == "Job" and .spec.backoffLimit == 0 and (.spec.template.spec.containers[0] | (.args[0] | contains("rclone cat") and (contains("rclone copy") | not)) and any(.env[]; .name == "SOURCE" and .value == "ruum-staging-blobs-x") and any(.env[]; .name == "HOME"))' "$RT/job.json" >/dev/null &&
  ok "restore test: the Job has the settings of the nightly copy and only reads" || bad "restore test: the Job: $(cat "$RT/job.json")"
grep -q '11111111' "$RT/out" && bad "restore test: prints a tenant" || ok "restore test: prints no tenant or object name"
rtest "a small difference of the counts passes" 0 live-count-journal 1005 restored-count-journal 1000
rtest "an old backup without this run's marker fails" "does not hold the marker" restored-marker 00000000000000000000000000000000
rtest "other migrations fail" "the migrations differ" restored-migrations '1:true'
rtest "an empty table fails" "users is empty in the restore" live-count-users 5 restored-count-users 0
rtest "missing rows fail" "1000 rows live, 900 restored" restored-count-nodes 900
rtest "a missing SpiceDB database fails" "cannot count spicedb:relation_tuple in the restored" no-relation_tuple-restored x
rtest "other journal content fails" "the content of the journal differs" restored-digest '50:ffffffffffffffffffffffffffffffff'
rtest "an empty live journal is not a pass" "no row to compare" live-digest '0:' restored-digest '0:'
rtest "no chunk to read is not a pass" "the blob copy is not tested" chunks ''
rtest "fewer than five chunks to read is not a pass, also when the Job compared them all" "chunks older than two days: 1, needed: 5" chunks "11111111-1111-7111-8111-111111111111/ab/ab$(printf '%062d' 1)" job-log 'chunks compared: 1'
rtest "a chunk with other bytes fails" "a copied chunk has other bytes" job-state Failed job-log 'a copied chunk has other bytes'
rtest "fewer chunks than asked fail" "the blob copy" job-log 'chunks compared: 1'
rtest "a restore that is not Ready fails" "did not become Ready" not-ready x
rtest "a left-over pg-restore stops the run" "a cluster pg-restore exists" leftover cluster.postgresql.cnpg.io/pg-restore
grep 'delete cluster' "$RT/deleted" | grep -vqE 'delete cluster -l ruum.space/restore-run=[0-9a-f]{16} ' && bad "restore test: deletes another run's cluster" || ok "restore test: another run's pg-restore is not deleted"
# Card CISAFE: one run at a time.
rtest "a run next to another one stops before it writes the marker" "another run is active" busy x
[[ ! -e "$RT/marker" && ! -e "$RT/created" ]] && ok "restore test: a second run changes nothing of the first" || bad "restore test: a second run writes next to the first"
rtest "a Lease that cannot be made for another reason stops the run and shows that reason" "cannot take the Lease pg-restore-test: Error from server (Forbidden)" no-right x
grep -q 'another run\|delete lease' "$RT/out" || [[ -e "$RT/marker" || -e "$RT/created" ]] && bad "restore test: an error of the API is called another run, or the run goes on" || ok "restore test: an error of the API is not called another run"
grep -A12 'name: pg-restore-from-operator' "$STG/charts/platform/templates/networkpolicies.yaml" | grep -qF 'kubernetes.io/metadata.name: cnpg-system' &&
  ok "restore test: the operator reaches pg-restore through the default deny" || bad "restore test: no network policy lets the operator reach pg-restore"
grep -qF 'NOT TESTED' "$STG/ops/status-steps.sh" && ok "status.sh says NOT TESTED without a passed restore test" || bad "status.sh does not show the restore test"

# --- the workflows (OPS-2, OPS-7) ------------------------------------------------------------
wf="$ROOT/.github/workflows"
unpinned() { grep -HnE '^[[:space:]]*(- )?uses:' "$1"/*.yml | grep -vE 'uses: (\./|[^@[:space:]]+@[0-9a-f]{40}([[:space:]]|$))'; }
[[ -z "$(unpinned "$wf")" ]] && ok "every action of the workflows is pinned by its commit" || bad "actions without a commit: $(unpinned "$wf" | sed 's/.*workflows.//')"
mkdir -p "$TMP/wf"; printf 'jobs:\n  a:\n    steps:\n      - uses: actions/checkout@v5\n' >"$TMP/wf/x.yml"
[[ -n "$(unpinned "$TMP/wf")" ]] && ok "the pin check refuses a tag" || bad "the pin check accepts a tag"
# The caches inside the actions of images.yml: tests/workflows.sh.
grep -v '^ *#' "$wf/images.yml" | grep -qE 'cache-(from|to):|type=gha|actions/cache|rust-cache' && bad "images.yml uses a cache that ci.yml can write, and signs the result" || ok "images.yml names no shared cache for the signed images"
grep -q 'No backups yet' "$wf"/*.yml && bad "a workflow still has the green placeholder of the restore test" || ok "no workflow reports a restore test that did not run"

[[ $failed == 0 ]] && echo "ops9 tests: all passed" || echo "ops9 tests: FAILED"
exit "$failed"
