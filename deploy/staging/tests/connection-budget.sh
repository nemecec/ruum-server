#!/usr/bin/env bash
# The connection budget of the platform cluster (backlog T-327, card REPORT-5): reads the pool
# sizes, replicas, role limits and max_connections from the charts and the code, and checks that
# the table in README.md "Connection budget of the platform cluster" says the same, that the
# gateway's role limit covers two replicas and a surge pod, and that the main pools of the
# steady state fit in max_connections less the superuser slots. Run at every pool or replica
# change (tests/run.sh runs it). Exit 1 on any failure; prints ok/FAIL per check.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
STG="${CONNECTION_BUDGET_STG:-$(cd "$HERE/.." && pwd)}"
ROOT="${CONNECTION_BUDGET_ROOT:-$(cd "$STG/../.." && pwd)}"
failed=0
ok() { printf 'ok   %s\n' "$*"; }
bad() { printf 'FAIL %s\n' "$*"; failed=1; }

cnpg="$STG/charts/platform/templates/cnpg.yaml"
values="$STG/charts/ruum/values.yaml"
max_conn="$(sed -n 's/^ *max_connections: "\([0-9]*\)"$/\1/p' "$cnpg")"
gw_limit="$(awk '/- name: ruum_gateway$/ { f = 1; next } f && /- name:/ { exit } f && /connectionLimit:/ { print $2; exit }' "$cnpg")"
for role in ruum ruum_app zitadel spicedb; do
  awk -v r="$role" '$0 ~ "- name: " r "$" { f = 1; next } f && /- name:/ { exit } f && /connectionLimit:/ { found = 1 } END { exit !found }' "$cnpg" &&
    bad "connection budget: the role $role has a connectionLimit; add it to the README table and this test"
done
reserved=3
grep -q 'superuser_reserved_connections' "$cnpg" && bad "connection budget: cnpg.yaml sets superuser_reserved_connections; read it here"
replicas_of() { awk -v s="$1:" '$0 == s { f = 1; next } f && /^[a-z]/ { f = 0 } f && /^  replicas:/ { print $2; exit }' "$values"; }
gw_replicas="$(replicas_of gateway)"
srv_replicas="$(replicas_of server)"
for t in gateway server; do
  grep -qF 'maxSurge: 1' "$STG/charts/ruum/templates/$t.yaml" || bad "connection budget: $t.yaml no longer has maxSurge 1"
done
gmain="$ROOT/crates/ruum-gateway/src/main.rs"
gw_main="$(sed -n 's/^ *\.max_connections(\([0-9]*\))$/\1/p' "$gmain" | head -1)"
[[ "$(grep -c 'max_connections(' "$gmain")" == 1 && "$(grep -c 'PgReportStore::pool(' "$gmain")" == 1 &&
  "$(grep -c 'PgVisitStore::pool(' "$gmain")" == 1 ]] ||
  bad "connection budget: the gateway has other pools than the lookups, the report store's and the visit store's"
# The visit store has its own pool, never the report state's (Kimi's final re-check of run 39).
grep -qE 'PgVisitStore::new\(report_pool' "$gmain" && bad "connection budget: the visit store uses the report store's pool"
gw_report="$(sed -n 's/^pub const REPORT_POOL_SIZE: u32 = \([0-9]*\);$/\1/p' "$ROOT/crates/ruum-gateway/src/reports/store.rs")"
gw_visit="$(sed -n 's/^pub const VISIT_POOL_SIZE: u32 = \([0-9]*\);$/\1/p' "$ROOT/crates/ruum-gateway/src/visit_store.rs")"
[[ "$gw_report" =~ ^[0-9]+$ && "$gw_visit" =~ ^[0-9]+$ ]] && gw_side=$((gw_report + gw_visit)) || gw_side=x
srv_main="$(sed -n '/var("RUUM_DB_MAX_CONNECTIONS")/,/unwrap_or/ s/.*\.unwrap_or(\([0-9]*\)),.*/\1/p' "$ROOT/crates/ruum-server/src/config.rs")"
grep -qF 'RUUM_DB_MAX_CONNECTIONS' "$STG/charts/ruum/templates/server.yaml" && bad "connection budget: the server chart sets RUUM_DB_MAX_CONNECTIONS; read it here"
core="$ROOT/crates/ruum-core/src"
const_of() { sed -n "s/^.*const $1: [a-z0-9]* = \([0-9]*\);$/\1/p" "$2"; }
holds="$(const_of LIMIT_LOCK_CONNECTIONS "$core/tenants/postgres.rs")"
admission="$(const_of ADMISSION_CONNECTIONS "$core/issues/postgres.rs")"
sites="$(const_of SITE_LOCK_CONNECTIONS "$core/apps/store/postgres.rs")"
live="$(const_of LIVE_SWITCH_CONNECTIONS "$core/apps/store/postgres.rs")"
migrations="$(const_of LOCK_CONNECTIONS "$core/databases/migrations.rs")"
run_holds="$(const_of RUN_HOLD_CONNECTIONS "$core/apps/store/postgres.rs")"
# Every number read above must be one.
for v in max_conn gw_limit gw_replicas srv_replicas gw_main gw_side srv_main holds admission sites live migrations run_holds; do
  [[ "${!v}" =~ ^[0-9]+$ ]] || { bad "connection budget: cannot read $v (got '${!v}')"; printf -v "$v" 0; }
done
srv_side=$((holds + admission + sites + live + migrations + run_holds))
migrate="$(sed -n 's/.*RUUM_DB_MAX_CONNECTIONS, value: "\([0-9]*\)".*/\1/p' "$STG/charts/ruum/templates/migrate-job.yaml")"
zitadel_replicas="$(sed -n 's/^replicaCount: \([0-9]*\)$/\1/p' "$STG/k8s/values/zitadel.yaml")"
grep -qF 'ZITADEL_DATABASE_POSTGRES_MAXOPENCONNS' "$STG/k8s/values/zitadel.yaml" && bad "connection budget: Zitadel's pool is set; read it here"
zitadel_pool=10 # Zitadel's default MaxOpenConns (cmd/defaults.yaml of v4.19.5)
grep -qE '^ZITADEL_VERSION=v4\.19\.5$' "$STG/versions.env" || bad "connection budget: another Zitadel version; check its default MaxOpenConns (10 in v4.19.5)"
spicedb="$STG/charts/platform/templates/spicedb.yaml"
spicedb_replicas="$(sed -n 's/^  replicas: \([0-9]*\)$/\1/p' "$spicedb" | head -1)"
for v in migrate zitadel_replicas spicedb_replicas; do
  [[ "${!v}" =~ ^[0-9]+$ ]] || { bad "connection budget: cannot read $v (got '${!v}')"; printf -v "$v" 0; }
done
grep -qF 'SPICEDB_DATASTORE_CONN_POOL' "$spicedb" && bad "connection budget: SpiceDB's pools are set; read them here"
spicedb_pool=30 # SpiceDB's default read (20) and write (10) pools (v1.56.2)
grep -qE '^SPICEDB_VERSION=v1\.56\.2$' "$STG/versions.env" || bad "connection budget: another SpiceDB version; check its default pools (20 + 10 in v1.56.2)"

gw_pods=$((gw_replicas + 1)) srv_pods=$((srv_replicas + 1))
zitadel_pods=$((zitadel_replicas + 1)) spicedb_pods=$((spicedb_replicas + 1))
gw_worst=$((gw_pods * (gw_main + gw_side)))
srv_worst=$((srv_pods * (srv_main + srv_side)))
readme="$STG/README.md"
row() { grep -qF -- "$1" "$readme" && ok "connection budget: README row $2" || bad "connection budget: README.md lacks the row: $1"; }
row "| \`ruum_gateway\` | ruum-gateway | $gw_pods | $gw_main | $gw_side | $gw_worst | $gw_limit |" ruum_gateway
row "| \`ruum_app\` | ruum-server | $srv_pods | $srv_main | $srv_side | $srv_worst | none |" ruum_app
row "| \`ruum\` | the migration Job | 1 | $migrate | 0 | $migrate | none |" ruum
row "| \`zitadel\` | Zitadel | $zitadel_pods | $zitadel_pool | 0 | $((zitadel_pods * zitadel_pool)) | none |" zitadel
row "| \`spicedb\` | SpiceDB | $spicedb_pods | $spicedb_pool | 0 | $((spicedb_pods * spicedb_pool)) | none |" spicedb
grep -qF "\`max_connections\` $max_conn" "$readme" || bad "connection budget: README.md does not say max_connections $max_conn"

(( gw_worst <= gw_limit )) && ok "connection budget: the gateway's role limit ($gw_limit) covers $gw_pods pods of $((gw_main + gw_side))" ||
  bad "connection budget: the gateway needs $gw_worst connections in a rollout, its role limit is $gw_limit"
steady=$((gw_replicas * (gw_main + gw_side) + srv_replicas * srv_main + zitadel_replicas * zitadel_pool + spicedb_replicas * spicedb_pool))
room=$((max_conn - reserved))
(( steady <= room )) && ok "connection budget: the main pools of the steady state fit ($steady of $room)" ||
  bad "connection budget: the main pools of the steady state need $steady of $room"
release=$((gw_worst + srv_pods * srv_main + migrate + zitadel_replicas * zitadel_pool + spicedb_replicas * spicedb_pool))
grep -qF "= $steady of $room" "$readme" && grep -qF "= $release," "$readme" && grep -qF "$srv_pods x $srv_side = $((srv_pods * srv_side))" "$readme" &&
  ok "connection budget: README states the steady state ($steady), a release ($release) and the side pools" ||
  bad "connection budget: README.md does not state the steady state $steady of $room, a release $release and the side pools $srv_pods x $srv_side"
[[ $failed == 0 ]] && echo "connection budget: all checks passed"
exit "$failed"
