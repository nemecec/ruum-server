#!/usr/bin/env bash
# Monthly restore test of the data cluster (card DATA-STG; the platform's is ops/restore-test.sh). In the
# tools container with the admin kubeconfig:
#
#   deploy/staging/tool.sh bash deploy/staging/ops/restore-test-data.sh
#
# It writes a marker into the live cluster and has its WAL archived, restores the backup of the current
# generation into a temporary cluster ruum-data/data-restore, and compares:
#   1. the marker: the restore holds what was archived last;
#   2. the databases and roles: the same names, and each role with the same rights to log in;
#   3. every customer database that may be opened (at most MAX_DATABASES, by random): the same tables with
#      the same digest over all their rows (a customer's write meanwhile makes a difference: run it again).
# Any difference, and any check that could not run, ends with an error. Only a run that passed all writes
# its time to the ConfigMap ruum-data/restore-test, which status.sh shows.
#
# It prints counts, no name of a customer's table and no row. It changes: one row of the table
# ruum_ops.restore_marker in the database ruum_home, one WAL switch, the Lease ruum-data/data-restore-test
# (one run at a time: they share the marker and the name data-restore) and the temporary cluster. It
# deletes the last two, and only those that carry the label of its own run. The temporary cluster needs 384 MiB of memory and room on a local-path disk, which the
# platform's Postgres shares. So it goes to the node of the instance of data/pg whose disk has the most
# free room, and only when the databases, 2 GiB of WAL and 4 GiB that must stay free fit there; over
# RESTORE_TEST_MAX_GB (default 5) it refuses too.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${RUUM_STAGING_WORK:-$HOME/.config/ruum/staging}"
export KUBECONFIG="${RESTORE_TEST_KUBECONFIG:-$WORK/kubeconfig}"
MAX_GB="${RESTORE_TEST_MAX_GB:-5}"
MAX_DATABASES="${RESTORE_TEST_MAX_DATABASES:-50}"
[[ "$MAX_GB" =~ ^[1-9][0-9]?$ && "$MAX_DATABASES" =~ ^[1-9][0-9]{0,3}$ ]] || { echo "RESTORE_TEST_MAX_GB or RESTORE_TEST_MAX_DATABASES is not a number" >&2; exit 64; }
log() { printf '==> %s\n' "$*" >&2; }
die() { printf 'FAIL restore test (data cluster): %s\n' "$*" >&2; exit 1; }
k() { kubectl -n ruum-data "$@"; }
# q POD DATABASE SQL: as the superuser over the local socket, with names of pg_catalog only. Only for the
# databases postgres and ruum_home: what is in a customer's database is read by `tables` alone.
q() {
  k exec "$1" -c postgres -- env "PGOPTIONS=-c search_path=pg_catalog,pg_temp -c row_security=off" \
    psql -U postgres -d "$2" -tAXq -v ON_ERROR_STOP=1 -c "$3" </dev/null
}

gen="$(k get cluster data -o 'jsonpath={.spec.plugins[0].parameters.serverName}')"
image="$(k get cluster data -o jsonpath='{.spec.imageName}')"
live="$(k get cluster data -o jsonpath='{.status.currentPrimary}')"
[[ "$gen" =~ ^data-[0-9]{12}$ && -n "$image" && "$live" =~ ^data-[0-9]+$ ]] || die "cannot read the live data cluster"
run="$(openssl rand -hex 8)"
[[ "$run" =~ ^[0-9a-f]{16}$ ]] || die "cannot name this run"
MINE="ruum.space/restore-run=$run"
cleanup() {
  k delete cluster -l "$MINE" --wait=false >/dev/null 2>&1 || log "look for a left cluster and delete it by hand: kubectl -n ruum-data delete cluster -l $MINE"
  k delete lease -l "$MINE" >/dev/null 2>&1 || log "delete it by hand: kubectl -n ruum-data delete lease -l $MINE"
}
trap cleanup EXIT
# `create` fails when the object is there, `apply` would take the other run's.
k create -f - >/dev/null <<YAML || die "cannot take the Lease data-restore-test (held since $(k get lease data-restore-test --ignore-not-found -o 'jsonpath={.spec.acquireTime}' 2>/dev/null || true)): another run is active, or one was killed. When no run is active: kubectl -n ruum-data delete lease data-restore-test"
apiVersion: coordination.k8s.io/v1
kind: Lease
metadata: { name: data-restore-test, namespace: ruum-data, labels: { ruum.space/restore-run: "$run" } }
spec: { holderIdentity: "$run", acquireTime: "$(date -u +%Y-%m-%dT%H:%M:%S.000000Z)" }
YAML
left="$(k get cluster data-restore --ignore-not-found -o name)" || die "cannot look for an older data-restore"
[[ -z "$left" ]] || die "a cluster data-restore exists (another run, or one that was killed). When no run is active: kubectl -n ruum-data delete cluster data-restore"
size="$(q "$live" postgres "select (sum(pg_database_size(oid)) / 1048576)::int8 from pg_database")" || die "cannot read the size"
[[ "$size" =~ ^[0-9]+$ ]] || die "the size is not a number"
(( size < MAX_GB * 1024 )) || die "the databases hold $size MiB, more than RESTORE_TEST_MAX_GB=$MAX_GB on a disk that the platform's Postgres shares"

room=0 node=""
for p in $(kubectl -n data get pods -l cnpg.io/cluster=pg,cnpg.io/podRole=instance --field-selector=status.phase=Running -o 'jsonpath={range .items[*]}{.metadata.name}/{.spec.nodeName}{"\n"}{end}'); do
  free="$(kubectl -n data exec "${p%%/*}" -c postgres -- df -Pm /var/lib/postgresql/data </dev/null | awk 'NR == 2 { print $4 }')" || free=""
  [[ "$free" =~ ^[0-9]+$ ]] || die "cannot read the free room next to ${p%%/*}"
  if (( free > room )); then room=$free node="${p#*/}"; fi
done
need=$((size + 2048 + 4096))
[[ -n "$node" ]] && (( room >= need )) || die "no node has room for the restore: $need MiB needed (with what must stay free), ${room} MiB free on ${node:-no node}"

marker="$(openssl rand -hex 16)"
[[ "$marker" =~ ^[0-9a-f]{32}$ ]] || die "cannot make a marker"
q "$live" ruum_home "create schema if not exists ruum_ops; create table if not exists ruum_ops.restore_marker (id text primary key); delete from ruum_ops.restore_marker; insert into ruum_ops.restore_marker values ('$marker')" >/dev/null ||
  die "cannot write the marker into the live cluster"
# A customer may write meanwhile: what the restore must hold is read before the WAL switch.
DATABASES="select datname from pg_database where datname ~ '^d_[0-9a-f]{16}\$' and datallowconn order by random() limit $MAX_DATABASES"
# What the operator writes again at a restore (its own databases, ruum_dbhost) counts by name only.
NAMES="select md5(string_agg(n, ',' order by n collate \"C\")) || ' ' || count(*) from (
  select 'd ' || datname || case when datname ~ '^d_' then datallowconn::text else '' end n from pg_database
  union all select 'r ' || rolname || case when rolname ~ '^r_' then concat_ws(' ', '', rolcanlogin, rolconnlimit, rolvaliduntil, md5(rolpassword)) else '' end
    from pg_authid where rolname ~ '^(r_|ruum_)') s"
# tables POD DATABASE: a digest over all rows of all tables, and the number of tables (ops/table-digest.sh
# says why it is no query).
tables() { k exec -i "$1" -c postgres -- bash -s -- "$2" <"$HERE/table-digest.sh"; }
databases="$(q "$live" postgres "$DATABASES")" || die "cannot list the live databases"
names_before="$(q "$live" postgres "$NAMES")" || die "cannot read the live roles"
CHECK_BACKUP_CLUSTER=ruum-data/data bash "$HERE/check-backup.sh" --wal-only || die "the WAL with the marker was not archived"

log "restoring $gen into ruum-data/data-restore ($size MiB) on $node ($room MiB free)"
k get cluster data -o json | jq --arg gen "$gen" --arg node "$node" --arg run "$run" '{
    apiVersion, kind, metadata: { name: "data-restore", namespace: "ruum-data", labels: { "ruum.space/restore-run": $run } },
    spec: {
      instances: 1, enablePDB: false, imageName: .spec.imageName, enableSuperuserAccess: false,
      storage: { size: "10Gi", storageClass: "local-path" },
      affinity: { nodeSelector: { "kubernetes.io/hostname": $node } },
      resources: { requests: { cpu: "50m", memory: "384Mi" }, limits: { memory: "768Mi" } },
      ephemeralVolumesSizeLimit: .spec.ephemeralVolumesSizeLimit,
      postgresql: { parameters: .spec.postgresql.parameters, pg_hba: ["host all all all reject"] },
      bootstrap: { recovery: { source: "origin", database: "ruum_home", owner: "ruum_dbhost", secret: { name: "data-dbhost" } } },
      externalClusters: [{ name: "origin", plugin: { name: "barman-cloud.cloudnative-pg.io",
        parameters: { barmanObjectName: "data-backup", serverName: $gen } } }] } }' |
  k create -f - >/dev/null || die "cannot make the temporary cluster"
k wait --for=condition=Ready cluster/data-restore --timeout=30m >/dev/null || die "data-restore did not become Ready in 30 minutes"
restored="$(k get cluster data-restore -o jsonpath='{.status.currentPrimary}')"
[[ "$restored" =~ ^data-restore-[0-9]+$ ]] || die "data-restore has no primary"

got="$(q "$restored" ruum_home "select id from ruum_ops.restore_marker")" || die "the restored cluster has no marker: the backup is older than the first restore test, or WAL files are missing"
[[ "$got" == "$marker" ]] || die "the restored cluster does not hold the marker of this run: the newest archived WAL was not restored"
log "the marker of this run is in the restored cluster"

names="$(q "$restored" postgres "$NAMES")" || die "cannot read the restored roles"
if [[ "$names" != "$names_before" ]]; then
  # A database or a password made between the reading and the WAL switch: compare with now too.
  [[ "$names" == "$(q "$live" postgres "$NAMES")" ]] || die "the databases and roles differ (live ${names_before#* }, restored ${names#* }); when customers were at work, run it again"
fi
log "${names#* } databases and roles are the same"

n=0 total=0
for db in $databases; do
  [[ "$db" =~ ^d_[0-9a-f]{16}$ ]] || die "a database has an unexpected name"
  b="$(tables "$restored" "$db")" || die "a restored database cannot be read (number $((n + 1)))"
  a="$(tables "$live" "$db")" || die "a live database cannot be read (number $((n + 1))); with 55P03 above, a customer held a lock on a table for a minute: run it again"
  [[ "$a" =~ ^[0-9a-f]{64}\ [0-9]+$ ]] || die "no digest of database number $((n + 1))"
  [[ "$a" == "$b" ]] || die "the tables of database number $((n + 1)) differ (${a#* } live, ${b#* } restored); when a customer wrote meanwhile, run it again"
  n=$((n + 1)) total=$((total + ${a#* }))
done
log "$n customer databases with $total tables have the same rows"
[[ $n -gt 0 ]] || die "no customer database to compare: the test proves nothing yet (make one first, README \"The data cluster\")"

k create configmap restore-test --from-literal="passed=$(date -u +%Y-%m-%dT%H:%M:%SZ)" --from-literal="generation=$gen" --dry-run=client -o yaml |
  k apply -f - >/dev/null || die "every check passed, but the result could not be recorded (ruum-data/restore-test)"
echo "restore test (data cluster): passed (marker, databases and roles, $total tables of $n databases)"
