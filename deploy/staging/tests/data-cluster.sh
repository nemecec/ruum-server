#!/usr/bin/env bash
# Tests of the data cluster on staging (card DATA-STG), offline: fake kubectl, talosctl and nc; needs jq
# and openssl, and with helm the rendered chart (a folder with on.yaml and off.yaml as $1; tests/run.sh
# makes it). What really runs is tested apart: scripts/pooler_check.sh (the image, the set-up, the pooler
# and the test app in containers).
# - the switch: off renders nothing of it, on needs an image by digest; one value turns all of it on;
# - k8s/apply-data.sh: stops before any change without the volume, the image, the secrets; writes the
#   Secrets of ruum-server last; off removes only those;
# - what the policies let through; ops/netpol-data.sh; ops/data-cluster-check.sh; ops/data-app-check.sh;
# - the names that several files must agree on.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="$(cd "$HERE/.." && pwd)"
ROOT="$(cd "$STG/../.." && pwd)"
R="${1:-}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
failed=0
ok() { printf 'ok   data cluster: %s\n' "$*"; }
bad() { printf 'FAIL data cluster: %s\n' "$*"; failed=1; }
has() { [[ "$OUT" == *"$1"* ]] && ok "$2" || { bad "$2 (no '$1')"; head -5 <<<"$OUT" | sed 's/^/     /'; }; }
# goes_on TEXT NAME: the last `run` ended with 0 and said TEXT. Another exit is a failure too (REVIEW-46).
goes_on() { if [[ $RC == 0 ]]; then has "$1" "$2"; else bad "$2 (exit $RC): $OUT"; fi; }
hasnt() { [[ "$OUT" != *"$1"* ]] && ok "$2" || bad "$2 ('$1' in the output)"; }

# --- the switch and the settings --------------------------------------------------------------
. "$STG/versions.env"
[[ "$DATA_CLUSTER" == on || "$DATA_CLUSTER" == off ]] && [[ "$DATA_NODE" =~ ^stg-[1-4]$ && "$DATA_VOLUME_GB" =~ ^[1-5][0-9]$ ]] &&
  [[ "$POOLER_IMAGE" =~ ^ghcr\.io/cloudnative-pg/pgbouncer:[0-9.]+@sha256:[0-9a-f]{64}$ ]] && ok "versions.env: the switch, the node, the volume and the pooler's image have a valid form" || bad "versions.env: a setting of the data cluster has another form"
. "$STG/ops/image-check.sh"
[[ "$DATA_CLUSTER" == off || "$DATA_POSTGRES_IMAGE" =~ $RUUM_DATA_IMAGE_RE ]] && ok "the switch is off, or the image is set by digest" || bad "DATA_CLUSTER is on without DATA_POSTGRES_IMAGE by digest"
[[ "$(grep -cF '{ image: ruum-postgres-data, file: deploy/images/ruum-postgres-data.Dockerfile }' "$ROOT/.github/workflows/images.yml")" == 2 ]] &&
  ok "images.yml builds and publishes ruum-postgres-data" || bad "images.yml does not build and publish ruum-postgres-data"
grep -q '^FROM ghcr\.io/cloudnative-pg/postgresql:17\.[0-9]*-standard-trixie@sha256:[0-9a-f]\{64\}$' "$ROOT/deploy/images/ruum-postgres-data.Dockerfile" && ok "its base is pinned by digest" || bad "the base of ruum-postgres-data is not pinned"
# One memory limit for the laptop stack (whose tests prove it) and staging.
a="$(sed -n 's/^limit="${RUUM_PG_PROCESS_DATA_KB:-\([0-9]*\)}"$/\1/p' "$ROOT/deploy/images/ruum-postgres-data/postgres")"
b="$(sed -n 's/^limit="${RUUM_PG_PROCESS_DATA_KB:-\([0-9]*\)}"$/\1/p' "$ROOT/deploy/dev/postgres-data/ruum-data-entrypoint.sh")"
[[ -n "$a" && "$a" == "$b" ]] && ok "the memory limit of a process is the same on the laptop and on staging ($a KiB)" || bad "the memory limits differ (staging '$a', laptop '$b')"
alias="$(sed -n 's/^pub const POOLER_ALIAS: &str = "\(.*\)";$/\1/p' "$ROOT/crates/ruum-core/src/runtime/mod.rs")"
[[ -n "$alias" ]] && grep -qxF "RUUM_DATA_APP_NAME=$alias" "$STG/k8s/apply-data.sh" && grep -qF "dnsNames: [$alias]" "$STG/charts/platform/templates/data-cluster.yaml" && grep -qxF "APP_HOST=$alias" "$ROOT/scripts/pooler_check.sh" &&
  ok "the sandbox, the pooler's certificate and the engine use one name ($alias)" || bad "the name of the pooler differs between the server, the certificate and apply-data.sh"
limit="$(sed -n 's/^ *app_connection_limit: \([0-9]*\),$/\1/p' "$ROOT/crates/ruum-dbengine/src/postgres/mod.rs" | head -1)"
ini="$STG/charts/platform/files/pgbouncer.ini"
[[ -n "$limit" ]] && grep -qxF "default_pool_size = $limit" "$ini" && grep -qxF "max_user_connections = $limit" "$ini" && ok "a pool has as many connections as an app role may have ($limit)" || bad "the pool size differs from app_connection_limit ($limit)"
tag="$(sed -n 's/^const TENANT_TAG: &str = "\(.*\)";$/\1/p' "$ROOT/crates/ruum-dbengine/src/postgres/app_roles.rs")"
dropped="$(sed -n 's/^const APP_DROPPED_WITH: &str = "\(.*\)";$/\1/p' "$ROOT/crates/ruum-dbengine/src/postgres/app_roles.rs")"
second="$(sed -n 's/^const SECOND: &str = "\(.*\)";$/\1/p' "$ROOT/crates/ruum-dbengine/src/postgres/app_roles.rs")"
holder="$(sed -n 's/^const HOLDER: &str = "\(.*\)";$/\1/p' "$ROOT/crates/ruum-dbengine/src/postgres/app_roles.rs")"
[[ -n "$tag" && -n "$dropped" && -n "$second" && -n "$holder" ]] && grep -qF "'^${tag}[0-9a-f]{16}(${second})?(${holder}([0-9a-f]{16}|-) [0-9]+)?(${dropped}d_[0-9a-f]{16})?\$'" "$ROOT/deploy/dev/postgres-data/initdb/10-ruum-data.sh" && ok "the pooler's login function knows app roles by the engine's comment" || bad "TENANT_TAG, SECOND, HOLDER or APP_DROPPED_WITH of the engine and 10-ruum-data.sh differ"
mark="$(sed -n 's/^pub(crate) const RESTORE_POINT: &str = "\(.*\)";$/\1/p' "$ROOT/crates/ruum-dbengine/src/postgres/copy.rs")"
[[ -n "$mark" ]] && grep -qF "IS '$mark'" "$ROOT/deploy/dev/postgres-data/initdb/10-ruum-data.sh" && ok "the set-up marks older restore points as the engine does" || bad "RESTORE_POINT of the engine and 10-ruum-data.sh differ"
# Every setting that apply-data.sh gives ruum-server is one that the server reads.
miss=""
for n in $(sed -n '/^data_cluster_setup() {/,/^}/p' "$STG/k8s/apply-data.sh" | grep "printf 'R\|\\\\nR" | grep -oE 'RUUM_[A-Z_]+=' | tr -d = | sort -u); do
  grep -qE "^$n (optional|required)$" "$ROOT/crates/ruum-server/env-names.txt" || miss+=" $n"
done
[[ -z "$miss" ]] && ok "the server reads every setting of the Secret ruum-data-cluster" || bad "settings that the server does not read:$miss"
for n in STG_PG_DATA_DBHOST_PASSWORD STG_PG_DATA_POOLER_PASSWORD; do
  grep -qF "add $n " "$STG/secrets-init.sh" && grep -qx "$n" <(bash "$STG/secrets-push.sh" --list) || bad "$n is not made by secrets-init.sh and sent by secrets-push.sh"
done

# --- the rendered chart -----------------------------------------------------------------------
if [[ -n "$R" ]]; then
  grep -qE 'ruum-data|data-pooler' "$R/off.yaml" && bad "with the switch off the chart renders a part of the data cluster" || ok "with the switch off the chart renders nothing of it"
  OUT="$(cat "$R/on.yaml")"
  # doc KIND NAME: one rendered object.
  doc() { awk -v k="kind: $1" -v n="$2" 'function out() { if (d ~ "\n" k "\n" && (d ~ "name: " n "[,\n ]")) printf "%s", d; d = "\n" } /^---/ { out(); next } { d = d $0 "\n" } END { out() }' "$R/on.yaml"; }
  keep=0
  for o in "Cluster data" "PersistentVolume ruum-data-1" "StorageClass ruum-data" "ObjectStore data-backup" "Certificate ruum-data-ca" \
    "NetworkPolicy default-deny" "NetworkPolicy data-clients" "NetworkPolicy data-operator" "NetworkPolicy data-egress"; do
    grep -qF 'helm.sh/resource-policy: keep' <<<"$(doc ${o% *} "${o#* }")" && keep=$((keep + 1)) || bad "${o} would be deleted with the switch off"
  done
  [[ $keep == 9 ]] && ok "nothing that holds data goes with the switch off, nor the policies around it (resource-policy keep)"
  grep -qF 'resource-policy' <<<"$(doc NetworkPolicy sandboxes-to-data-pooler)" && bad "the sandboxes' way to the pooler stays with the switch off" || ok "the sandboxes' way goes with the switch off"
  c="$(doc Cluster data)"
  grep -qF 'storageClass: ruum-data' <<<"$c" && grep -qF 'path: /var/mnt/ruum-data' <<<"$(doc PersistentVolume ruum-data-1)" && ok "customer data is on the volume of its own, not on local-path" || bad "the data cluster is not on its own volume"
  grep -qE 'log_min_messages: log$' <<<"$c" && grep -qE 'log_min_error_statement: panic$' <<<"$c" && grep -qE 'log_statement: none$' <<<"$c" && ok "the log holds no statement and no error of a customer" || bad "the log of Postgres can hold values of customers"
  grep -qE 'max_worker_processes: "0"$' <<<"$c" && ok "no parallel workers: a session is one process with one memory limit" || bad "a session can start parallel workers, each with a memory limit of its own"
  grep -qF 'enableSuperuserAccess: false' <<<"$c" && ! grep -qE '^ *managed:' <<<"$c" && ok "no superuser password and no managed roles" || bad "the data cluster has a superuser password or managed roles"
  h="$(awk '/pg_hba:/ { on = 1; next } on && !/^ *- / { on = 0 } on' <<<"$c")"
  [[ "$(tail -n 1 <<<"$h" | tr -d " '-")" == hostallallallreject && "$(grep -c "'host " <<<"$h")" == 1 && "$(grep -c "'hostssl .* scram-sha-256'" <<<"$h")" == 3 ]] && ok "pg_hba.conf: TLS and SCRAM only, everything else refused" || bad "pg_hba.conf lets something else in"
  [[ "$(awk "/^# Source: .*data-cluster.yaml/ { on = 1; next } /^# Source:/ { on = 0 } on" "$R/on.yaml" | grep -cE "^kind: Secret$")" == 0 ]] && ok "the chart holds no Secret" || bad "the chart renders a Secret"
  p="$(doc NetworkPolicy sandboxes-to-data-pooler)"
  grep -qF 'namespace: ruum-apps' <<<"$p" && grep -qF 'app: data-pooler' <<<"$p" && ! grep -q 'cnpg.io' <<<"$p" && ok "sandboxes may reach the pooler, not Postgres" || bad "the sandboxes' policy names something else than the pooler"
  p="$(doc NetworkPolicy data-clients)"
  [[ "$(grep -oE 'app: [a-z-]+' <<<"$p" | sort | tr '\n' ' ')" == "app: data-pooler app: ruum-server " ]] && ok "only the pooler and ruum-server are clients of Postgres" || bad "Postgres has other clients: $(grep -oE 'app: [a-z-]+' <<<"$p" | tr '\n' ' ')"
  p="$(doc NetworkPolicy default-deny)"
  grep -qF 'policyTypes: [Ingress, Egress]' <<<"$p" && grep -qF 'podSelector: {}' <<<"$p" && ok "everything else in and out is closed" || bad "ruum-data has no default deny in both directions"
else
  echo "== data cluster: the rendered chart is skipped (no helm)"
fi

# --- k8s/apply-data.sh ------------------------------------------------------------------------
IMG="ghcr.io/nemecec/ruum-postgres-data@sha256:$(printf '%064d' 9)"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout "$TMP/k" -out "$TMP/ca.crt" -days 3000 -subj /CN=t 2>/dev/null
apply() { # apply FUNCTION [VAR=VALUE...]: runs it with fakes; $OUT, the calls in $TMP/calls
  local fn="$1"
  shift
  : >"$TMP/calls"
  OUT="$(env DATA_CLUSTER=on DATA_NODE=stg-3 "DATA_POSTGRES_IMAGE=$IMG" STG_PG_DATA_DBHOST_PASSWORD="$(printf 'd%.0s' {1..40})" \
    STG_PG_DATA_POOLER_PASSWORD="$(printf 'p%.0s' {1..40})" SCW_BACKUP_ACCESS_KEY=ak SCW_BACKUP_SECRET_KEY=sk FAKE_VOL='ready /dev/sdb1' \
    CALLS="$TMP/calls" CA="$TMP/ca.crt" STG="$STG" FN="$fn" "$@" bash -c '
      set -euo pipefail
      HERE="$STG/k8s"
      log() { echo "log $*"; }
      die() { echo "DIE $*"; exit 1; }
      k() {
        local in=""
        case "$*" in *"-f -"* | *"exec -i"* | *"=/dev/stdin"*) in="$(cat)" ;; esac
        printf "k %s\n" "$*" >>"$CALLS"
        case "$*" in
          *"get node "*) echo 10.20.1.13 ;;
          *"get configmap ruum-release"*) [[ -n "${NO_RELEASE:-}" ]] || echo "{\"data\":{\"server\":\"ghcr.io/nemecec/ruum-server@sha256:$(printf "%064d" 1)\",\"previous\":\"${PREVIOUS-$(printf "%040d" 2)}\"}}" ;;
          *currentPrimary*) echo "${FAKE_PRIMARY-data-1}" ;;
          *"get secret data-server-tls"*) base64 <"$CA" ;;
          *"wait --for=condition=Ready"*) [[ -z "${FAKE_NOT_READY:-}" ]] ;;
          *"exec -i data-1"*bash*) [[ "$(head -n 1 <<<"$in")" == dddd* ]] && grep -q "CREATE ROLE ruum_dbhost" <<<"$in" && [[ -z "${FAKE_SETUP_FAILS:-}" ]] ;;
          *"exec -i data-1"*psql*) [[ -z "${FAKE_CHECK_FAILS:-}" ]] ;;
        esac
      }
      secret() { cat >"$CALLS.$1.$2"; printf "secret %s %s\n" "$1" "$2" >>"$CALLS"; }
      talosctl() { [[ -n "$FAKE_VOL" ]] || return 1; echo "{\"spec\":{\"phase\":\"${FAKE_VOL%% *}\",\"location\":\"${FAKE_VOL#* }\"}}"; }
      bash() { if [[ "$1" == */check-backup.sh ]]; then echo "backup $CHECK_BACKUP_CLUSTER $2" >>"$CALLS"; [[ -z "${FAKE_NO_BACKUP:-}" ]]; else command bash "$@"; fi; }
      . "$STG/ops/image-check.sh"
      cosign_verify_provenance() { [[ -z "${FAKE_UNSIGNED:-}" ]]; }
      ghcr_digest() { [[ -z "${NO_IMAGE:-}" ]] || return 1; [[ "$1 $2" == "nemecec/ruum-server $(printf "%040d" 2)" ]] && printf "sha256:%064d" 2; }
      ghcr_label() { [[ "$2" == space.ruum.data-cluster && "$1" != "${UNREADABLE:-}" ]] || return 1; [[ "$1" == *"${OLD:-none}" ]] || echo "${LABEL:-pooler-2}"; }
      . "$HERE/apply-data.sh"
      "$FN"' 2>&1)"
  RC=$?
}
apply data_cluster_check
[[ $RC == 0 ]] && ok "the check passes with the image, the secrets and the volume" || bad "the check fails: $OUT"
for v in NO_RELEASE=1 PREVIOUS=; do apply data_cluster_check "$v"; [[ $RC == 0 ]] && ok "and with $v (a new cluster)" || bad "the check fails with $v: $OUT"; done
grep -qxF 'LABEL space.ruum.data-cluster="pooler-2"' "$ROOT/deploy/images/ruum-server.Dockerfile" && ok "the server image says that it knows the pooler" || bad "ruum-server.Dockerfile lacks the label space.ruum.data-cluster"
for v in LABEL=pooler "OLD=$(printf '%064d' 1)" "OLD=$(printf '%064d' 2)" "UNREADABLE=ghcr.io/nemecec/ruum-server@sha256:$(printf '%064d' 2)" NO_IMAGE=1 PREVIOUS=main "DATA_POSTGRES_IMAGE=" "DATA_POSTGRES_IMAGE=ghcr.io/nemecec/ruum-postgres-data:main" "FAKE_UNSIGNED=1" "STG_PG_DATA_DBHOST_PASSWORD=" "STG_PG_DATA_POOLER_PASSWORD=short" \
  "FAKE_VOL=" "FAKE_VOL=waiting /dev/sdb1" "FAKE_VOL=ready /dev/sda6" "FAKE_VOL=ready null" "DATA_CLUSTER=" "DATA_CLUSTER=yes"; do
  apply data_cluster_check "$v"
  [[ $RC != 0 && "$OUT" == *DIE* ]] && ! grep -qE 'apply|create|secret ' "$TMP/calls" && ok "stops before any change: ${v:0:60}" || bad "goes on with $v: $OUT"
done
apply data_cluster_setup
[[ $RC == 0 && "$(grep -nE '^(backup|secret)' "$TMP/calls" | cut -d: -f2-)" == "backup ruum-data/data --wal-only"$'\n'"secret ruum ruum-data-cluster" ]] && ok "ruum-server gets the address last, after the roles, the checks and the first archived WAL" || bad "the order of the set-up: $(cat "$TMP/calls") $OUT"
s="$(cat "$TMP/calls.ruum.ruum-data-cluster" 2>/dev/null)"
grep -qE '^RUUM_DBHOST_URL=postgres://ruum_dbhost:d+@data-rw\.ruum-data\.svc\.cluster\.local:5432/postgres\?sslmode=verify-full&sslrootcert=/data-ca/ca\.crt$' <<<"$s" && grep -qx 'RUUM_APP_DB_SSLMODE=verify-full' <<<"$s" && ok "both ways are verify-full" || bad "a connection without a checked certificate"
grep -qF 'RUUM_DATA_SKIP_CLOSED=1' "$TMP/calls" && ok "the set-up leaves databases that the engine closed alone" || bad "the set-up opens closed databases while customers work"
grep -qE 'd{40}|p{40}' "$TMP/calls" && bad "a password is in an argument of kubectl" || ok "no password is in an argument of kubectl"
[[ "$OUT" != *dddddddd* && "$OUT" != *pppppppp* ]] && ok "no password is printed" || bad "a password is printed"
for v in FAKE_NOT_READY FAKE_SETUP_FAILS FAKE_CHECK_FAILS FAKE_NO_BACKUP; do
  apply data_cluster_setup "$v=1"
  [[ $RC != 0 ]] && ! grep -q '^secret ruum' "$TMP/calls" && ok "ruum-server gets no address after $v" || bad "ruum-server gets the address after $v"
done
apply data_cluster_setup DATA_CLUSTER=off
[[ $RC == 0 && "$(cat "$TMP/calls")" == "k -n ruum delete secret ruum-data-cluster data-ca --ignore-not-found" ]] && ok "off takes the two Secrets away and touches nothing else" || bad "off does more: $(cat "$TMP/calls")"
ap="$STG/k8s/apply.sh"
line() { grep -nxF -- "$1" "$ap" | head -1 | cut -d: -f1; }
c="$(line data_cluster_check)" n="$(line 'k apply -f "$HERE/manifests/namespaces.yaml" >/dev/null')" s1="$(line data_cluster_secrets)" p="$(grep -nF -- '--selector name=platform sync' "$ap" | cut -d: -f1)" s2="$(line '(set -e; data_cluster_setup)')" r="$(line ruum_restart_secret_readers)"
[[ -n "$c" && -n "$n" && -n "$s1" && -n "$p" && -n "$s2" && -n "$r" && "$c" -lt "$n" && "$s1" -lt "$p" && "$p" -lt "$s2" && "$s2" -lt "$r" ]] && ok "apply.sh: check, secrets, charts, set-up, then the restart of ruum-server" || bad "apply.sh calls the parts in another order ($c $n $s1 $p $s2 $r)"
grep -qF 'ruum-data/data-pooler' "$STG/ops/secret-readers.sh" && ok "a changed certificate or password restarts the pooler" || bad "the pooler is not in RUUM_SECRET_READERS"

# --- ops/netpol-data.sh -------------------------------------------------------------------------
mkdir -p "$TMP/ops" "$TMP/ops2"
section() { # section [VAR=VALUE...]: with fake probes that answer from the list $OPEN
  OUT="$(env OPS="$STG/ops" OPEN="$OPEN" SW="$SW" "$@" bash -c '
    fail=0 infra=0
    T="$(mktemp -d)"; mkdir "$T/ops"; cp "$OPS/netpol-data.sh" "$T/ops/"; echo "DATA_CLUSTER=$SW" >"$T/versions.env"
    kread() { [[ "$1" != --nonempty ]] || shift; "$@"; }
    kread_err() { echo "no error"; }
    kubectl() {
      case "$*" in
        *"get service data-rw data-pooler"*) [[ -n "${NOSVC:-}" ]] || printf "service/data-rw\nservice/data-pooler\n" ;;
        *"service data-rw"*) printf 10.96.2.1 ;; *"service data-pooler"*) printf 10.96.2.2 ;;
        *cnpg.io/cluster=data*) printf 10.244.2.1 ;; *app=data-pooler*) printf 10.244.2.2 ;;
        *"service pg-rw"*) printf 10.96.1.6 ;; *ruum-server-internal*) printf 10.96.1.4 ;; *spicedb*) printf 10.96.1.7 ;;
        *) echo "unexpected $*" >&2; return 1 ;;
      esac
    }
    probe() {
      local who="$1" t
      while [[ "$1" != -- ]]; do case "$1" in app=*) who="${1#app=}" ;; esac; shift; done; shift
      for t in "$@"; do if grep -qxF "$who $t" <<<"$OPEN"; then echo "$t open"; else echo "$t closed"; fi; done
    }
    check() { if grep -qxF "$3 $4" <<<"$2"; then echo "PASS $1 -> $3 $4"; else echo "FAIL $1 -> $3 want $4"; fail=1; fi; }
    . "$T/ops/netpol-data.sh"
    rm -rf "$T"
    echo "fail=$fail"' 2>&1)"
}
GOOD="$(printf '%s\n' "sandbox_probe 10.96.2.2:5432" "sandbox_probe 10.244.2.2:5432" "ruum-server 10.96.2.1:5432" "ruum-server 10.244.2.1:5432" "data_out 10.244.2.1:5432")"
SW=on OPEN="$GOOD"; section; has "fail=0" "the live probe passes when every path is as the policies say"
[[ "$(grep -c '^PASS' <<<"$OUT")" == 25 ]] && ok "the live probe checks 25 paths" || bad "the live probe checks $(grep -c '^PASS' <<<"$OUT") paths"
for o in "sandbox_probe 10.96.2.1:5432" "sandbox_probe 10.244.2.1:5432" "ruum-gateway 10.96.2.2:5432" "pod_probe 10.96.2.1:5432" "data_out 10.96.1.6:5432" "ruum-edge 10.96.2.1:5432"; do
  OPEN="$GOOD"$'\n'"$o"; section; has "fail=1" "an open path fails the probe: $o"
done
OPEN="$(grep -v data_out <<<"$GOOD")"; section; has "FAIL data-cluster -> 10.244.2.1:5432" "a probe out of Postgres that proves nothing fails"
OPEN="$GOOD"; section NOSVC=1; has "FAIL the data cluster" "a missing data cluster fails with the switch on"
SW=off; section NOSVC=1; has "SKIP the data cluster" "and is a SKIP with the switch off"; has "fail=0" "without a failure"
section; has "SKIP the data cluster" "also when the kept cluster still has its Service (off after on)"
grep -qF '/netpol-data.sh"' "$STG/ops/netpol-probe.sh" && ok "netpol-probe.sh runs the section" || bad "netpol-probe.sh does not run netpol-data.sh"

# --- ops/data-cluster-check.sh and ops/data-app-check.sh, with a fake kubectl -------------------------
mkdir -p "$TMP/bin"
cat >"$TMP/bin/kubectl" <<'EOF'
#!/usr/bin/env bash
all="$*"
now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
case "$all" in
  *"get nodes -o"*) printf 'n1\n' ;;
  *stats/summary*) echo "{\"node\":{\"fs\":{\"availableBytes\":${NODE_FREE:-5000000000},\"capacityBytes\":14965000000}}}" ;;
  *proxy/configz*) printf '%s' "${CONFIGZ-{\"kubeletconfig\":{\"imageGCHighThresholdPercent\":75,\"imageGCLowThresholdPercent\":65\}\}}" ;;
  *"get cluster data -o json") echo "{\"spec\":{\"plugins\":[{\"parameters\":{\"serverName\":\"data-202612010000\"}}]},\"status\":{\"currentPrimary\":\"data-1\",\"conditions\":[{\"type\":\"Ready\",\"status\":\"${READY:-True}\"},{\"type\":\"ContinuousArchiving\",\"status\":\"${ARCH:-True}\"}]}}" ;;
  *"get cluster data-restore"*) printf '%s' "${RESTORING:-}" ;;
  *"get lease data-restore-test"*) [[ -z "${LEASE_ERR:-}" ]] || { echo "Error from server (Forbidden)" >&2; exit 1; }; printf '%s' "${LEASE:-}" ;;
  *"get cluster data"*) printf data-1 ;;
  *"get backups"*) echo "{\"items\":[{\"spec\":{\"cluster\":{\"name\":\"${BACKUP_OF:-data}\"}},\"status\":{\"phase\":\"completed\",\"stoppedAt\":\"${BACKUP_AT:-$(now)}\"}}]}" ;;
  *"df -P"*) printf '%s /dev/sdb1\n%s\n' "${USED:-12}" "${LIMIT-134217728}" ;;
  *"deployment data-pooler"*) printf '%s' "${POOLERS-1}" ;;
  *"secret ruum-data-cluster"*) printf '%s' "${KEYS-RUUM_DBHOST_URL RUUM_KUBE_POOLER }" ;;
  *"configmap restore-test"*) printf '%s %s' "${TESTED-$(now)}" "${TESTED_GEN-data-202612010000}" ;;
  *"ruum.env=live"*) printf '%b' "${LIVE_PODS-live-1\n}" ;;
  *"ruum.env=preview"*) printf '%b' "${PREVIEW_PODS-preview-1\n}" ;;
  *"exec live-1"*"/state"*) echo "${LIVE_STATE:-{\"rows\":20,\"pseudonyms\":0,\"clear\":20,\"sslmode\":\"verify-full\",\"ca\":true\}}" ;;
  *"exec live-1"*"/delete"*) echo '{"rows":0,"pseudonyms":0,"clear":0,"sslmode":"verify-full","ca":true}' ;;
  *"exec live-1"*"/isolation"*) jq -cn --argjson n "$([[ "$all" == *other=d_* ]] && echo 9 || echo 8)" --argjson c "$([[ "$all" == *cluster=1* ]] && echo true || echo false)" --arg o "${LEAK:-}" '[range($n) | {key: "thing \(.)", value: "refused"}] | from_entries | if $c then .["Postgres without the pooler"] = "refused" else . end | if $o != "" then del(.["thing 0"]) | .[$o] = $w else . end' --arg w "${LEAK_AS:-OPEN}" ;;
  *"exec live-1"*"/memory"*) echo "{\"query\":\"${MEMORY:-refused}\"}" ;;
  *"exec preview-1"*"/state"*) echo "${PREVIEW_STATE:-{\"rows\":20,\"pseudonyms\":20,\"clear\":0\}}" ;;
  *pg_postmaster_start_time*) if [[ -n "${RESTARTS:-}" ]]; then date +%N; else echo then; fi ;;
  *client_addr*) printf '%s\n' "${FROM:-10.244.2.2}" ;;
  *"app=data-pooler"*) printf '10.244.2.2\n' ;;
  *pg_stat_activity*) echo d_00000000000000aa ;;
  *pg_database*) echo "${OTHER_DB-d_00000000000000bb}" ;;
  *"service data-rw"*) printf '%s' "${DATA_IP-10.96.2.1}" ;;
  *) echo "fake kubectl: unexpected $all" >&2; exit 9 ;;
esac
EOF
chmod +x "$TMP/bin/kubectl"
run() { local s="$1"; shift; local e=(); while [[ "${1:-}" == *=* && "${1:-}" != --* ]]; do e+=("$1"); shift; done; OUT="$(env PATH="$TMP/bin:$PATH" KUBECONFIG=/none KUBE_READ_TRIES=1 KUBE_READ_PAUSE=0 ${e[@]+"${e[@]}"} bash "$STG/ops/$s" "$@" 2>&1)"; RC=$?; }
run data-cluster-check.sh DATA_CLUSTER=on
[[ $RC == 0 ]] && ! grep -qE 'FAIL|NOTE' <<<"$OUT" && ok "the check of a healthy cluster passes" || bad "the check of a healthy cluster: $OUT"
for v in "READY=False" "ARCH=False" "BACKUP_AT=2026-01-01T00:00:00.123Z" "BACKUP_OF=data-restore" "USED=80" "LIMIT=unlimited" "LIMIT=" "POOLERS=" "KEYS=RUUM_DBHOST_URL " "NODE_FREE=2300000000" "CONFIGZ=" "CONFIGZ=not json" 'CONFIGZ={"kubeletconfig":{}}' "RESTORING=2026-01-01T00:00:00Z" "RESTORING=x" LEASE_ERR=1 "DATA_CLUSTER=maybe"; do
  run data-cluster-check.sh DATA_CLUSTER=on "$v"
  [[ $RC == 1 && "$OUT" == *FAIL* ]] && ok "the check fails with $v" || bad "the check passes with $v: $OUT"
done
run data-cluster-check.sh DATA_CLUSTER=on "RESTORING=$(date -u +%Y-%m-%dT%H:%M:%SZ)"; goes_on "NOTE data cluster: a restore test runs" "a restore test that runs is a NOTE"
for v in 2026-01-01T00:00:00.000000Z 2999-01-01T00:00:00.000000Z x; do run data-cluster-check.sh DATA_CLUSTER=on "LEASE=$v"; goes_on "NOTE data cluster: a restore test that was killed left its Lease (since $v)" "a left Lease is a NOTE ($v, T-575)"; done
run data-cluster-check.sh DATA_CLUSTER=on "LEASE=$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)"; [[ $RC == 0 && "$OUT" != *Lease* ]] && ok "the Lease of a restore test that runs is no NOTE" || bad "a fresh Lease: $OUT"
run data-cluster-check.sh DATA_CLUSTER=on TESTED=; goes_on "NOTE data cluster: no restore test" "no restore test is a NOTE"
for v in "TESTED=2026-01-01T00:00:00Z" "TESTED=2999-01-01T00:00:00Z"; do run data-cluster-check.sh DATA_CLUSTER=on "$v"; goes_on "NOTE data cluster: no restore test" "nor does one count with $v"; done
for v in "TESTED_GEN=data-202611010000" TESTED_GEN=; do run data-cluster-check.sh DATA_CLUSTER=on "$v"; goes_on "was for another generation of the backups" "a restore test of another generation is a NOTE ($v)"; done
run data-cluster-check.sh DATA_CLUSTER=off NODE_FREE=3000000000; goes_on "NOTE disk of n1" "the disks of the nodes are checked with the switch off too (O-85)"
has "PASS disk of n1: the kubelet removes unused images above 75 % of /var, down to 65 %" "the clean-up of images as committed passes (O-85)"
run data-cluster-check.sh DATA_CLUSTER=off 'CONFIGZ={"kubeletconfig":{"imageGCHighThresholdPercent":85,"imageGCLowThresholdPercent":80}}'
goes_on "NOTE disk of n1: the kubelet removes unused images above 85 % of /var, down to 80 %; wanted: above 75 %, down to 65 % (" "a node with the kubelet's default thresholds is a NOTE"
APP=0190f0f0-0000-7000-8000-000000000002
run data-app-check.sh --app "$APP"
[[ $RC == 0 ]] && has "all checks passed" "the test app passes" || bad "the test app: $OUT"
for v in "LIVE_PODS=" 'LIVE_PODS=live-1\nlive-2\n' 'LIVE_STATE={"error":"ECONNREFUSED"}' 'LIVE_STATE={"rows":20,"clear":20,"sslmode":"prefer","ca":false}' 'LIVE_STATE={"rows":20,"clear":0,"sslmode":"verify-full","ca":true}' \
  "DATA_IP=" "LEAK=the database postgres" "MEMORY=OPEN" "RESTARTS=1" "FROM=10.244.9.9" 'PREVIEW_STATE={"rows":20,"pseudonyms":19,"clear":1}' 'PREVIEW_STATE={"rows":0,"pseudonyms":0,"clear":0}'; do
  run data-app-check.sh "$v" --app "$APP"
  [[ $RC == 1 && "$OUT" == *FAIL* ]] && ok "the test app's check fails with ${v:0:60}" || bad "the test app's check passes with $v: $OUT"
done
run data-app-check.sh "LEAK=the list of passwords" "LEAK_AS=failed (42P01)" --app "$APP"
[[ $RC == 1 && "$OUT" == *"FAIL not checked, the try ended with another error: 42P01 the list of passwords"* && "$OUT" != *"the app reaches"* ]] && ok "a try that failed for another reason is not checked, not reached" || bad "a try that failed for another reason: exit $RC, $OUT"
run data-app-check.sh PREVIEW_PODS= --app "$APP"; [[ $RC == 3 ]] && has "BLOCKED no preview" "no preview is BLOCKED, not a pass" || bad "no preview: exit $RC"
run data-app-check.sh OTHER_DB= --app "$APP"; [[ $RC == 3 ]] && ok "no second database is BLOCKED" || bad "no second database: exit $RC"
run data-app-check.sh --app "$APP" --delete-rows; [[ $RC == 0 ]] && has "with --expect-rows 20" "the restore test says how many rows must come back" || bad "--delete-rows: $OUT"
run data-app-check.sh --app "$APP" --expect-rows 20; [[ $RC == 0 ]] && ok "the rows are back after the restore" || bad "--expect-rows: $OUT"
run data-app-check.sh --app "$APP" --expect-rows 21; [[ $RC == 1 ]] && ok "a missing row after the restore fails" || bad "a missing row passes"
run data-app-check.sh --app x; [[ $RC == 2 ]] && ok "a bad app ID is refused" || bad "a bad app ID: exit $RC"
# ops/check-capacity.sh: with one node away, what can move must fit on the others.
cap() { # cap <memory of the pod that can move>
  mkdir -p "$TMP/cap"
  cat >"$TMP/cap/kubectl" <<EOF
#!/usr/bin/env bash
case "\$*" in
  *"get nodes"*) echo '{"items":[{"metadata":{"name":"a"},"status":{"allocatable":{"memory":"2097152Ki"}}},{"metadata":{"name":"b"},"status":{"allocatable":{"memory":"2Gi"}}}]}' ;;
  *) echo '{"items":[
    {"metadata":{"ownerReferences":[{"kind":"Node"}]},"spec":{"nodeName":"a","containers":[{"resources":{"requests":{"memory":"1Gi"}}}]},"status":{"phase":"Running"}},
    {"metadata":{"ownerReferences":[{"kind":"DaemonSet"}]},"spec":{"nodeName":"b","containers":[{"resources":{"requests":{"memory":"1Gi"}}}]},"status":{"phase":"Running"}},
    {"metadata":{},"spec":{"nodeName":"a","volumes":[{"persistentVolumeClaim":{"claimName":"x"}}],"containers":[{"resources":{}}]},"status":{"phase":"Running"}},
    {"metadata":{},"spec":{"nodeName":"a","containers":[{"resources":{"requests":{"memory":"9Gi"}}}]},"status":{"phase":"Succeeded"}},
    {"metadata":{},"spec":{"nodeName":"a","overhead":{"memory":"64Mi"},"containers":[{"resources":{"requests":{"memory":"$1"}}}]},"status":{"phase":"Running"}}]}' ;;
esac
EOF
  chmod +x "$TMP/cap/kubectl"
  OUT="$(PATH="$TMP/cap:$PATH" KUBECONFIG=/none bash "$STG/ops/check-capacity.sh" 2>&1)"; RC=$?
}
cap 960Mi; [[ $RC == 0 ]] && has "without a: 2048 MiB to place, 2048 MiB on the other nodes" "the capacity check: the pods that stay with a node do not count when it is away" || bad "check-capacity: $OUT"
cap 961Mi; [[ $RC == 1 ]] && has "DOES NOT FIT" "one MiB more does not fit" || bad "check-capacity passes: $OUT"
[[ "$OUT" != *NOTE* ]] || bad "check-capacity: a NOTE without a reason: $OUT"
# Card CAPACITY: Talos's own requests are back.
dns() { # dns <cpu of coredns>
  cat >"$TMP/cap/kubectl" <<EOF
#!/usr/bin/env bash
case "\$*" in
  *"get nodes"*) echo '{"items":[{"metadata":{"name":"a"},"status":{"allocatable":{"memory":"2Gi"}}},{"metadata":{"name":"b"},"status":{"allocatable":{"memory":"2Gi"}}}]}' ;;
  *) echo '{"items":[
    {"metadata":{"namespace":"kube-system","name":"coredns-1"},"spec":{"nodeName":"a","containers":[{"resources":{"requests":{"cpu":"$1","memory":"70Mi"}}}]},"status":{"phase":"Running"}},
    {"metadata":{"namespace":"kube-system","name":"kube-proxy-1"},"spec":{"nodeName":"a","containers":[{"resources":{"requests":{"cpu":"20m"}}}]},"status":{"phase":"Running"}},
    {"metadata":{"namespace":"other","name":"coredns-2"},"spec":{"nodeName":"a","containers":[{"resources":{"requests":{"cpu":"1"}}}]},"status":{"phase":"Running"}}]}' ;;
esac
EOF
  OUT="$(PATH="$TMP/cap:$PATH" KUBECONFIG=/none bash "$STG/ops/check-capacity.sh" 2>&1)"; RC=$?
}
dns 100m; [[ $RC == 0 && "$(grep -c NOTE <<<"$OUT")" == 1 ]] && has "NOTE coredns asks for 100m CPU" "the capacity check says when Talos's requests are back" || bad "check-capacity: $OUT"
dns 20m; [[ $RC == 0 && "$OUT" != *NOTE* ]] && ok "no note for the requests of ours" || bad "check-capacity: $OUT"
cap 1x; [[ $RC != 0 ]] && ok "an unreadable quantity stops the check" || bad "check-capacity passes with an odd quantity"

# The restore test reads what is in a customer's database through ops/table-digest.sh only; that this runs
# nothing of the customer is tested with a hostile database on a real Postgres in scripts/pooler_check.sh.
rt="$STG/ops/restore-test-data.sh"
[[ "$(grep -cE '\(tables "\$(live|restored)" "\$db"\)' "$rt")" == 2 ]] && ! grep -qE 'q "\$[a-z]+" "?\$db' "$rt" && ok "the restore test reads customers' databases through table-digest.sh only" || bad "the restore test queries a customer's database"
bash "$STG/ops/table-digest.sh" postgres >/dev/null 2>&1; [[ $? == 64 ]] && ok "table-digest.sh takes the name of a customer's database only" || bad "table-digest.sh takes any database"

grep -qF 'LOCK_TIMEOUT_S="${LOCK_TIMEOUT_S:-60}"' "$STG/ops/table-digest.sh" && ok "table-digest.sh waits for a customer's lock for one minute (T-538; the wait itself: pooler_check.sh)" || bad "table-digest.sh has another time for a lock"
for v in 0 1000 "1s -c x=y"; do LOCK_TIMEOUT_S="$v" bash "$STG/ops/table-digest.sh" d_00000000000000aa >/dev/null 2>&1; [[ $? == 64 ]] && ok "table-digest.sh refuses LOCK_TIMEOUT_S=$v" || bad "table-digest.sh takes LOCK_TIMEOUT_S=$v"; done

# The restore test against a cluster in files (card REVIEW-46): one run at a time, and a run deletes only
# what it made. The stand-in of check-backup.sh runs between the marker and the restore.
RT="$TMP/rt"
mkdir -p "$RT/ops" "$RT/bin"
cp "$rt" "$RT/ops/restore-test-data.sh"
printf '#!/usr/bin/env bash\neval "${MEANWHILE:-}"\n' >"$RT/ops/check-backup.sh"
: >"$RT/ops/table-digest.sh"
cat >"$RT/bin/kubectl" <<'EOF'
#!/usr/bin/env bash
# $S/Lease and $S/Cluster hold the label of the run that made the object.
all="$*"
drop() { [[ ! -e "$S/$1" || "$(cat "$S/$1")" != "$2" ]] || rm "$S/$1"; }
case "$all" in
  *"get cluster data -o json") echo '{"apiVersion":"postgresql.cnpg.io/v1","kind":"Cluster"}' ;;
  *"get cluster data "*serverName*) printf data-202612010000 ;;
  *"get cluster data "*imageName*) printf image ;;
  *"get cluster data "*currentPrimary*) printf data-1 ;;
  *"get cluster data-restore --ignore-not-found"*) [[ ! -e "$S/Cluster" ]] || echo cluster/data-restore ;;
  *"get cluster data-restore "*currentPrimary*) printf data-restore-1 ;;
  *"get lease data-restore-test"*) printf 2026-12-01T00:00:00Z ;;
  *"get pods"*) echo pg-1/n1 ;;
  *"df -Pm"*) printf 'Filesystem\nx 1 1 99999\n' ;;
  *"create configmap restore-test"*) echo result ;;
  *"create -f -" | *"apply -f -")
    in="$(cat)"
    [[ "$in" != result ]] || { touch "$S/passed"; exit 0; }
    kind="$(grep -oE 'Lease|Cluster' <<<"$in" | head -1)"
    [[ "$all" == *apply* || ! -e "$S/$kind" ]] || { echo "Error from server (AlreadyExists)" >&2; exit 1; }
    grep -oE 'restore-run"?: "[0-9a-f]+' <<<"$in" | grep -oE '[0-9a-f]+$' >"$S/$kind" || echo "no label" >"$S/$kind" ;;
  *"delete cluster -l ruum.space/restore-run="*) drop Cluster "$(grep -oE 'run=[0-9a-f]+' <<<"$all" | cut -d= -f2)" ;;
  *"delete lease -l ruum.space/restore-run="*) drop Lease "$(grep -oE 'run=[0-9a-f]+' <<<"$all" | cut -d= -f2)" ;;
  *"delete cluster data-restore"*) rm -f "$S/Cluster" ;;
  *"wait --for=condition=Ready cluster/data-restore"*) [[ -z "${NOT_READY:-}" ]] ;;
  *"bash -s -- d_"*) cat >/dev/null; printf '%064d 3\n' 1 ;;
  *pg_database_size*) echo 10 ;;
  *"insert into ruum_ops.restore_marker"*) grep -oE "'[0-9a-f]{32}'" <<<"$all" | tr -d "'" >"$S/marker" ;;
  *"select id from ruum_ops.restore_marker"*) cat "$S/marker" ;;
  *"select datname from pg_database"*) echo d_00000000000000aa ;;
  *"select md5(string_agg"*) echo "abc 5" ;;
  *) echo "fake kubectl: unexpected $all" >&2; exit 9 ;;
esac
EOF
chmod +x "$RT/bin/kubectl"
# restore [VAR=VALUE...]: one run on the cluster in $S.
restore() { OUT="$(env PATH="$RT/bin:$PATH" S="$S" RT="$RT" "$@" bash "$RT/ops/restore-test-data.sh" 2>&1)"; RC=$?; }
fresh() { S="$RT/s$1"; mkdir "$S"; }
fresh 1; restore
[[ $RC == 0 && -e "$S/passed" && ! -e "$S/Lease" && ! -e "$S/Cluster" ]] && ok "the restore test passes, and leaves neither its cluster nor its Lease" || bad "the restore test: exit $RC, $(ls "$S"): $OUT"
fresh 2; restore NOT_READY=1
[[ $RC == 1 && ! -e "$S/passed" && ! -e "$S/Lease" && ! -e "$S/Cluster" ]] && ok "a restore test that fails leaves nothing either" || bad "a restore test that fails: exit $RC, $(ls "$S"): $OUT"
fresh 3; restore MEANWHILE='MEANWHILE= bash "$RT/ops/restore-test-data.sh" >"$S/second" 2>&1; echo $? >"$S/second-rc"; cp "$S/Lease" "$S/lease-then" 2>/dev/null || true'
[[ $RC == 0 && "$(cat "$S/second-rc")" == 1 && -s "$S/lease-then" ]] && grep -qF "cannot take the Lease data-restore-test (held since 2026-12-01T00:00:00Z)" "$S/second" && ok "a second run stops before the marker, and the first one goes on and passes" || bad "two runs at once: exit $RC, second $(cat "$S/second-rc" "$S/second" 2>&1): $OUT"
fresh 4; restore MEANWHILE='echo 0f >"$S/Cluster"'
[[ $RC == 1 && "$(cat "$S/Cluster" 2>/dev/null)" == 0f && ! -e "$S/Lease" ]] && ok "a cluster data-restore that another one made meanwhile is neither used nor deleted" || bad "the cluster of another one: exit $RC, $(ls "$S"): $OUT"

[[ $failed == 0 ]] && echo "data cluster: all passed"
exit "$failed"
