#!/usr/bin/env bash
# Monthly restore test (DESIGN 5.2: an untested backup is not a backup; card OPS-9). On the Mac, in
# the tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/restore-test.sh
#
# It writes a marker row into the live database and has its WAL archived, restores the backup of
# the current generation into a temporary cluster data/pg-restore, and compares:
#   1. the marker: the restore holds what was archived last, not an old backup;
#   2. the versions in _sqlx_migrations: the same list;
#   3. exact row counts of the tables below in the databases ruum, spicedb and zitadel: at most 1 %
#      and COUNT_SLACK rows apart (writes go on meanwhile), and never empty when live has rows;
#   4. the content of the newest journal rows from before the test: the same digest;
#   5. five random chunks that the restored database names, read back from the blob copy at
#      Scaleway through the crypt key: the same bytes as in the live bucket (a Job in ops).
# Any difference, and any check that could not run, ends with an error. Only a run that passed all
# five writes its time to the ConfigMap data/restore-test, which status.sh shows.
#
# It changes: the row in ruum_ops.restore_marker of the live database (a schema of its own, owned by
# postgres, one row), one WAL switch, the Lease data/pg-restore-test (one run at a time), and the
# temporary cluster and Job. It deletes the last three, and only those of its own run. About
# 0.8 GB of memory for a few minutes. It prints counts, no row, tenant or object name.
#
# The full disaster-recovery rehearsal is `up.sh --apply --restore-from <generation>` on a new
# cluster: it starts Zitadel on the restored database with the escrowed master key (review 1 S-6).
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export KUBECONFIG="${RESTORE_TEST_KUBECONFIG:-$WORK/kubeconfig}"
# Provisional (no measurement yet): rows that may be written between the two counts.
COUNT_SLACK="${RESTORE_TEST_COUNT_SLACK:-10}"
SAMPLES=5
PAUSE="${RESTORE_TEST_PAUSE:-5}"
log() { printf '==> %s\n' "$*" >&2; }
die() { printf 'FAIL restore test: %s\n' "$*" >&2; exit 1; }
k() { kubectl -n data "$@"; }
# q POD DATABASE SQL: one value or list; an error of psql or kubectl is an error of q.
q() { k exec "$1" -c postgres -- psql -U postgres -d "$2" -tAX -v ON_ERROR_STOP=1 -c "$3"; }

gen="$(k get cluster pg -o jsonpath='{.spec.plugins[0].parameters.serverName}')"
image="$(k get cluster pg -o jsonpath='{.spec.imageName}')"
live="$(k get cluster pg -o jsonpath='{.status.currentPrimary}')"
[[ "$gen" =~ ^pg-[0-9]{12}$ && -n "$image" && "$live" =~ ^pg-[0-9]+$ ]] || die "cannot read the live cluster pg"
run="$(openssl rand -hex 8)"
[[ "$run" =~ ^[0-9a-f]{16}$ ]] || die "cannot name this run"
MINE="ruum.space/restore-run=$run"
job="restore-test-$(date -u +%Y%m%d%H%M%S)"
cleanup() {
  k delete cluster -l "$MINE" --wait=false >/dev/null 2>&1 || log "look for a left cluster and delete it by hand: kubectl -n data delete cluster -l $MINE"
  kubectl -n ops delete job "$job" --wait=false --ignore-not-found >/dev/null 2>&1 || true
  k delete lease -l "$MINE" >/dev/null 2>&1 || log "delete it by hand: kubectl -n data delete lease -l $MINE"
}
trap cleanup EXIT
# One run at a time: two would share the marker and the name pg-restore. `create` fails when the object is
# there, `apply` would take the other run's. Only that error means another run.
taken=0
said="$(k create -f - 2>&1 >/dev/null <<YAML
apiVersion: coordination.k8s.io/v1
kind: Lease
metadata: { name: pg-restore-test, namespace: data, labels: { ruum.space/restore-run: "$run" } }
spec: { holderIdentity: "$run", acquireTime: "$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)" }
YAML
)" || taken=1
if [[ $taken != 0 ]]; then
  [[ "$said" == *"(AlreadyExists)"* ]] || die "cannot take the Lease pg-restore-test: $(tail -n 1 <<<"$said" | head -c 300)"
  die "cannot take the Lease pg-restore-test (held since $(k get lease pg-restore-test --ignore-not-found -o 'jsonpath={.spec.acquireTime}' 2>/dev/null || true)): another run is active, or one was killed. When no run is active: kubectl -n data delete lease pg-restore-test"
fi
left="$(k get cluster pg-restore --ignore-not-found -o name)" || die "cannot look for an older pg-restore"
[[ -z "$left" ]] || die "a cluster pg-restore exists (another run, or one that was killed). When no run is active: kubectl -n data delete cluster pg-restore"

# 1. The marker, then its WAL into the archive (ops/check-backup.sh waits for it).
marker="$(openssl rand -hex 16)"
[[ "$marker" =~ ^[0-9a-f]{32}$ ]] || die "cannot make a marker"
q "$live" ruum "create schema if not exists ruum_ops; create table if not exists ruum_ops.restore_marker (id text primary key, at timestamptz not null default now()); delete from ruum_ops.restore_marker; insert into ruum_ops.restore_marker (id) values ('$marker')" >/dev/null ||
  die "cannot write the marker into the live database"
bash "$HERE/check-backup.sh" --wal-only || die "the WAL with the marker was not archived"

log "restoring $gen into data/pg-restore"
k create -f - >/dev/null <<YAML || die "cannot make the temporary cluster"
apiVersion: postgresql.cnpg.io/v1
kind: Cluster
metadata:
  name: pg-restore
  namespace: data
  labels: { ruum.space/restore-run: "$run" }
spec:
  instances: 1
  imageName: $image
  enableSuperuserAccess: false
  storage: { size: 10Gi, storageClass: local-path }
  resources:
    requests: { cpu: 50m, memory: 384Mi }
    limits: { memory: 768Mi }
  bootstrap:
    recovery:
      source: origin
      database: ruum
      owner: ruum
  externalClusters:
    - name: origin
      plugin:
        name: barman-cloud.cloudnative-pg.io
        parameters:
          barmanObjectName: pg-backup
          serverName: $gen
YAML
k wait --for=condition=Ready cluster/pg-restore --timeout=30m >/dev/null || die "pg-restore did not become Ready in 30 minutes"
restored="$(k get cluster pg-restore -o jsonpath='{.status.currentPrimary}')"
[[ "$restored" =~ ^pg-restore-[0-9]+$ ]] || die "pg-restore has no primary"

got="$(q "$restored" ruum "select id from ruum_ops.restore_marker")" || die "the restored database has no marker table: the backup is older than the first restore test, or WAL files are missing"
[[ "$got" == "$marker" ]] || die "the restored database does not hold the marker of this run: the newest archived WAL was not restored"
log "the marker of this run is in the restored database"

# 2. The schema version.
versions="select coalesce(string_agg(version::text || ':' || success::text, ',' order by version), '') from _sqlx_migrations"
a="$(q "$live" ruum "$versions")" || die "cannot read the live migrations"
b="$(q "$restored" ruum "$versions")" || die "cannot read the restored migrations"
[[ -n "$a" && "$a" == "$b" ]] || die "the migrations differ between the live and the restored database"
log "the migrations are the same"

# 3. Exact counts (never pg_stat_user_tables: statistics do not survive a recovery).
for t in ruum:tenants ruum:users ruum:memberships ruum:nodes ruum:journal ruum:chunks \
  spicedb:relation_tuple spicedb:namespace_config zitadel:eventstore.events2; do
  a="$(q "$live" "${t%%:*}" "select count(*) from ${t#*:}")" || die "cannot count $t in the live cluster"
  b="$(q "$restored" "${t%%:*}" "select count(*) from ${t#*:}")" || die "cannot count $t in the restored cluster"
  [[ "$a" =~ ^[0-9]+$ && "$b" =~ ^[0-9]+$ ]] || die "a count of $t is not a number"
  d=$(( a > b ? a - b : b - a ))
  (( a == 0 || b > 0 )) || die "$t is empty in the restore ($a rows live)"
  (( d <= a / 100 + COUNT_SLACK )) || die "$t: $a rows live, $b restored (at most 1 % and $COUNT_SLACK apart)"
  log "$t: $a rows live, $b restored"
done

# 4. Content: journal rows are written once. Rows from before the test only, the newest 5000.
digest="select count(*) || ':' || coalesce(md5(string_agg(r, '|' order by r)), '') from (select j::text as r from journal j where at < (select at - interval '10 minutes' from ruum_ops.restore_marker) order by at desc, tenant_id, seq limit 5000) s"
a="$(q "$live" ruum "$digest")" || die "cannot read the live journal"
b="$(q "$restored" ruum "$digest")" || die "cannot read the restored journal"
[[ "$a" =~ ^[1-9][0-9]*:[0-9a-f]{32}$ ]] || die "the live journal has no row to compare"
[[ "$a" == "$b" ]] || die "the content of the journal differs between the live and the restored database"
log "the content of ${a%%:*} journal rows is the same"

# 5. The blob copy: chunks of the restored database that at least one nightly copy has seen.
paths="$(q "$restored" ruum "select tenant_id || '/' || left(encode(hash, 'hex'), 2) || '/' || encode(hash, 'hex') from chunks where created_at < now() - interval '2 days' order by random() limit $SAMPLES")" ||
  die "cannot read the restored chunks"
[[ -n "$paths" ]] || die "no chunk is older than two days: the blob copy is not tested"
while read -r p; do
  [[ "$p" =~ ^[0-9a-f-]{36}/[0-9a-f]{2}/[0-9a-f]{64}$ ]] || die "a chunk has an unexpected name"
done <<<"$paths"
n="$(wc -l <<<"$paths" | tr -d ' ')"
[[ "$n" == "$SAMPLES" ]] || die "chunks older than two days: $n, needed: $SAMPLES"
# The Job has the image, the settings and the keys of the nightly copy (charts/platform blob-copy.yaml);
# only its command differs, and that one only reads.
# shellcheck disable=SC2016 # the script runs in the pod
script='set -eu; set -o pipefail
export RCLONE_CONFIG_SECURE_PASSWORD="$(rclone obscure "$CRYPT_PASSWORD")"
export RCLONE_CONFIG_SECURE_PASSWORD2="$(rclone obscure "$CRYPT_SALT")"
ok=0
for p in $CHUNKS; do
  a="$(rclone cat --s3-no-check-bucket "hetzner:$SOURCE/$p" | sha256sum)" || { echo "a live chunk is not readable"; exit 1; }
  b="$(rclone cat --s3-no-check-bucket "secure:$p" | sha256sum)" || { echo "a copied chunk is not readable"; exit 1; }
  [ "$a" != "$(printf "" | sha256sum)" ] || { echo "a live chunk is empty"; exit 1; }
  [ "$a" = "$b" ] || { echo "a copied chunk has other bytes"; exit 1; }
  ok=$((ok + 1))
done
echo "chunks compared: $ok"'
kubectl -n ops get cronjob blob-copy -o json |
  jq -e --arg name "$job" --arg script "$script" --arg chunks "$(tr '\n' ' ' <<<"$paths")" '
    (.spec.jobTemplate.spec.template.spec.containers[0].args[0] | capture("hetzner:(?<b>[a-z0-9.-]+) secure:").b) as $source
    | {apiVersion: "batch/v1", kind: "Job", metadata: {name: $name, namespace: "ops"},
       spec: (.spec.jobTemplate.spec | .backoffLimit = 0 | .activeDeadlineSeconds = 600
         | .template.spec.containers[0].args = [$script]
         | .template.spec.containers[0].env += [{name: "CHUNKS", value: $chunks}, {name: "SOURCE", value: $source}])}' |
  kubectl -n ops create -f - >/dev/null || die "cannot start the Job that reads the blob copy"
state=""
for _ in $(seq 1 130); do
  state="$(kubectl -n ops get job "$job" -o json | jq -r '[.status.conditions[]? | select(.status == "True") | .type] | if index("Complete") then "Complete" elif index("Failed") then "Failed" else "" end')" || state=""
  [[ -z "$state" ]] || break
  sleep "$PAUSE"
done
out="$(kubectl -n ops logs "job/$job" 2>/dev/null | tail -n 1 | LC_ALL=C tr -cd 'A-Za-z0-9 :.,_-' | cut -c1-200)" || out=""
[[ "$state" == Complete && "$out" == "chunks compared: $n" ]] || die "the blob copy (job ${state:-not finished}): ${out:-no output}"
log "$n chunks of the blob copy have the bytes of the live bucket"

k create configmap restore-test --from-literal="passed=$(date -u +%Y-%m-%dT%H:%M:%SZ)" --from-literal="generation=$gen" --dry-run=client -o yaml |
  k apply -f - >/dev/null || die "every check passed, but the result could not be recorded (data/restore-test)"
echo "restore test: passed (marker, migrations, counts, journal content, $n chunks of the blob copy)"
