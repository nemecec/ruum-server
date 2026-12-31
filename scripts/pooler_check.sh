#!/usr/bin/env bash
# Checks the way of an app to its database on staging (card DATA-STG), without a cluster: the staging
# image of the data cluster (deploy/images/ruum-postgres-data.Dockerfile), its set-up script
# (deploy/dev/postgres-data/initdb/10-ruum-data.sh), its pg_hba.conf and the pooler with the files that
# charts/platform mounts, in two containers on a network of their own; and the reader of the monthly restore
# test (deploy/staging/ops/table-digest.sh) on a hostile database. Needs docker and openssl.
#
#   scripts/pooler_check.sh            the checks
#   scripts/pooler_check.sh --memory   also measures how many sessions at their memory limit the
#                                      container of the data cluster holds (MEMORY, default 1024m)
#
# PG_IMAGE: use this image instead of building one. It prints PASS and FAIL lines; exit 1 on a FAIL.
set -uo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FILES="$ROOT/deploy/staging/charts/platform/files"
POOLER_IMAGE="$(sed -n 's/^POOLER_IMAGE=//p' "$ROOT/deploy/staging/versions.env")"
MEMORY="${MEMORY:-1024m}"
id="pooler-check-$$"
T="$(mktemp -d)"
failed=0
pass() { printf 'PASS %s\n' "$*"; }
fail() { printf 'FAIL %s\n' "$*"; failed=1; }
# yes TEXT WANT GOT; no TEXT PATTERN GOT (the login or statement was refused for this reason).
yes() { [[ "$3" == "$2" ]] && pass "$1" || fail "$1: $(tail -n 2 <<<"$3" | cut -c1-200)"; }
no() { grep -Eq -- "$2" <<<"$3" && pass "$1" || fail "$1: $(tail -n 2 <<<"$3" | cut -c1-200)"; }
cleanup() {
  docker rm -f -v "$id-pg" "$id-pooler" "$id-app" >/dev/null 2>&1
  docker network rm "$id" >/dev/null 2>&1
  [[ -n "${PG_IMAGE_GIVEN:-}" ]] || docker rmi "$id-image" >/dev/null 2>&1
  rm -rf "$T"
}
trap cleanup EXIT
die() { echo "pooler_check: $*" >&2; docker logs --tail 30 "$id-pg" >&2 2>/dev/null; docker logs --tail 30 "$id-pooler" >&2 2>/dev/null; exit 1; }
[[ -n "$POOLER_IMAGE" ]] || die "no POOLER_IMAGE in deploy/staging/versions.env"
if [[ -n "${PG_IMAGE:-}" ]]; then PG_IMAGE_GIVEN=1; else
  PG_IMAGE="$id-image"
  docker build -q -f "$ROOT/deploy/images/ruum-postgres-data.Dockerfile" -t "$PG_IMAGE" "$ROOT" >/dev/null || die "cannot build the image"
fi

# Certificates like those of the cluster: one CA, a certificate per server name.
PG_HOST=data-rw.ruum-data.svc.cluster.local
APP_HOST=db.ruum.internal
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout "$T/ca.key" -out "$T/ca.crt" -days 2 -subj "/CN=test data ca" 2>/dev/null || die "openssl"
for n in "pg $PG_HOST" "pooler $APP_HOST"; do
  read -r f name <<<"$n"
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout "$T/$f.key" -out "$T/$f.csr" -subj "/CN=$name" 2>/dev/null
  printf 'subjectAltName=DNS:%s\n' "$name" >"$T/$f.ext"
  openssl x509 -req -in "$T/$f.csr" -CA "$T/ca.crt" -CAkey "$T/ca.key" -CAcreateserial -days 2 -extfile "$T/$f.ext" -out "$T/$f.crt" 2>/dev/null || die "openssl"
done
DBHOST_PW="$(openssl rand -hex 20)" POOLER_PW="$(openssl rand -hex 20)" APP_PW="$(openssl rand -hex 32)"
mkdir "$T/auth" "$T/tls"
printf '"ruum_pooler" "%s"\n' "$POOLER_PW" >"$T/auth/userlist.txt"
cp "$T/pooler.crt" "$T/tls/tls.crt"; cp "$T/pooler.key" "$T/tls/tls.key"; cp "$T/ca.crt" "$T/tls/ca.crt"
chmod -R a+rX "$T"
docker network create "$id" >/dev/null || die "docker network"

# The data cluster: the settings of templates/data-cluster.yaml that matter here.
docker run -d --name "$id-pg" --network "$id" --network-alias "$PG_HOST" --memory "$MEMORY" --memory-swap "$MEMORY" --shm-size 64m \
  -v "$T:/t:ro" -v "$FILES/data-pg_hba.conf:/hba:ro" -v "$ROOT/deploy/dev/postgres-data/initdb:/setup:ro" "$PG_IMAGE" bash -c '
  set -e; export PGDATA=/tmp/pg; initdb -A trust -U postgres >/dev/null
  { echo "local all all trust"; cat /hba; } >$PGDATA/pg_hba.conf
  install -m 0600 /t/pg.key /tmp/pg.key
  exec postgres -c listen_addresses="*" -c unix_socket_directories=/tmp -c ssl=on -c ssl_cert_file=/t/pg.crt \
    -c ssl_key_file=/tmp/pg.key -c max_connections=100 -c shared_buffers=128MB \
    -c max_worker_processes=0 -c max_logical_replication_workers=0' >/dev/null || die "docker run"
for _ in $(seq 1 60); do docker exec "$id-pg" pg_isready -q -h /tmp && break; sleep 1; done
su() { docker exec -i "$id-pg" psql -h /tmp -U postgres -XAtq -v ON_ERROR_STOP=1 "$@"; }
docker exec -e PGHOST=/tmp -e "RUUM_DBHOST_PASSWORD=$DBHOST_PW" -e "RUUM_DATA_POOLER_PASSWORD=$POOLER_PW" "$id-pg" bash /setup/10-ruum-data.sh >/dev/null || die "the set-up script failed"
docker exec -e PGHOST=/tmp -e "RUUM_DBHOST_PASSWORD=$DBHOST_PW" -e "RUUM_DATA_POOLER_PASSWORD=$POOLER_PW" "$id-pg" bash /setup/10-ruum-data.sh >/dev/null &&
  pass "the set-up script runs twice on the staging image" || fail "the set-up script does not run twice"

# Two databases and the roles as the engine makes them (app_roles.rs make_cluster_role).
DB=d_00000000000000aa OTHER=d_00000000000000bb APP=r_00000000000000a1 ENDED=r_00000000000000a2 PLATFORM=r_00000000000000a3 OFF=r_00000000000000a4
dbhost() { docker exec -i -e "PGPASSWORD=$DBHOST_PW" -e PGSSLMODE=verify-full -e PGSSLROOTCERT=/t/ca.crt "$id-pg" psql -h "$PG_HOST" -U ruum_dbhost -XAtq -v ON_ERROR_STOP=1 "$@"; }
{
  for d in $DB $OTHER; do echo "create database $d; revoke connect, temporary on database $d from public;"; done
  for r in $APP $ENDED $PLATFORM $OFF; do
    echo "create role $r login noinherit connection limit 5 password '$APP_PW' valid until 'tomorrow'; grant connect on database $DB to $r;"
  done
  for r in $APP $ENDED $OFF; do echo "comment on role $r is 'ruum: app of 0123456789abcdef';"; done
} | dbhost -d postgres >/dev/null || die "ruum_dbhost cannot make databases and roles over verify-full TLS"
pass "ruum_dbhost makes databases and roles over TLS with the server's name checked"
for e in postgis vector; do
  dbhost -d "$DB" -c "create extension $e" >/dev/null && pass "ruum_dbhost creates the extension $e" || fail "the extension $e"
done

# On a cluster that serves (RUUM_DATA_SKIP_CLOSED=1) the set-up leaves a closed database alone.
dbhost -d postgres -c "alter database $OTHER allow_connections false"
seen="$(su -d postgres -c "select xmin from pg_database where datname = '$OTHER'")"
docker exec -e PGHOST=/tmp -e RUUM_DATA_SKIP_CLOSED=1 -e "RUUM_DBHOST_PASSWORD=$DBHOST_PW" -e "RUUM_DATA_POOLER_PASSWORD=$POOLER_PW" "$id-pg" bash /setup/10-ruum-data.sh >/dev/null &&
  [[ "$(su -d postgres -c "select xmin from pg_database where datname = '$OTHER'")" == "$seen" ]] && pass "the set-up does not touch a closed database of a cluster that serves" || fail "the set-up opened a closed database"
dbhost -d postgres -c "alter database $OTHER allow_connections true"
# A copy (a restore point) never has the CONNECT rights of its source.
dbhost -d postgres -c "create database d_00000000000000cc template $DB"
yes "an app role has no CONNECT on a copy of its database" f "$(su -d postgres -c "select d.datacl::text ~ '$APP' from (select coalesce(datacl, '{}') datacl from pg_database where datname = 'd_00000000000000cc') d")"

docker run -d --name "$id-pooler" --network "$id" --network-alias "$APP_HOST" --read-only \
  -v "$FILES/pgbouncer.ini:/etc/ruum-pooler/pgbouncer.ini:ro" -v "$T/auth:/etc/ruum-pooler/auth:ro" -v "$T/tls:/etc/ruum-pooler/tls:ro" \
  --entrypoint pgbouncer "$POOLER_IMAGE" /etc/ruum-pooler/pgbouncer.ini >/dev/null || die "docker run (the pooler)"
# app ROLE DATABASE [psql options]: a client as an app has it (the URL of its binding).
app() {
  local role="$1" db="$2"; shift 2
  docker exec -i -e "PGPASSWORD=${PW:-$APP_PW}" -e "PGSSLMODE=${MODE:-verify-full}" -e PGSSLROOTCERT=/t/ca.crt -e PGCONNECT_TIMEOUT=10 \
    "$id-pg" psql -h "${HOST:-$APP_HOST}" -U "$role" -d "$db" -XAtq -v ON_ERROR_STOP=1 "$@" 2>&1
}
for _ in $(seq 1 30); do app "$APP" "$DB" -c 'select 1' >/dev/null && break; sleep 1; done

yes "an app logs in through the pooler as its own role, TLS verify-full" "$APP|$DB" "$(app "$APP" "$DB" -c 'select session_user, current_database()')"
yes "the pooler's own connection to Postgres has TLS" t "$(app "$APP" "$DB" -c 'select ssl from pg_stat_ssl where pid = pg_backend_pid()')"
no "a wrong password is refused" 'authentication failed' "$(PW=wrong app "$APP" "$DB" -c 'select 1')"
no "a client without TLS is refused" 'TLS required|SSL required|server closed' "$(MODE=disable app "$APP" "$DB" -c 'select 1')"
no "an app role opens no other database" 'permission denied for database' "$(app "$APP" "$OTHER" -c 'select 1')"
no "an app role does not open the database postgres" 'permission denied for database' "$(app "$APP" postgres -c 'select 1')"
no "a platform role never logs in at the pooler" 'authentication failed|no such user' "$(app "$PLATFORM" "$DB" -c 'select 1')"
no "ruum_dbhost never logs in at the pooler" 'authentication failed|no such user' "$(PW=$DBHOST_PW app ruum_dbhost postgres -c 'select 1')"
no "a superuser never logs in at the pooler" 'authentication failed|no such user' "$(app postgres postgres -c 'select 1')"
no "an app role has no admin console" 'not allowed|authentication failed|no such' "$(app "$APP" pgbouncer -c 'show pools')"
no "an app role cannot ask for a verifier" 'permission denied' "$(app "$APP" "$DB" -c "select * from pg_authid")"
yes "nobody but the pooler's role runs ruum_pooler.login()" ruum_pooler "$(su -d postgres -c "select string_agg(rolname, ',') from pg_roles where not rolsuper and has_function_privilege(oid, 'ruum_pooler.login(text)', 'execute') and has_schema_privilege(oid, 'ruum_pooler', 'usage')")"
no "Postgres itself refuses a client without TLS" 'pg_hba.conf rejects' "$(HOST=$PG_HOST MODE=disable app "$APP" "$DB" -c 'select 1')"

# An ended password while the pool holds an open connection of the role: the first login leaves one.
yes "a role logs in before its password ends" 1 "$(app "$ENDED" "$DB" -c 'select 1')"
dbhost -d postgres -c "alter role $ENDED valid until 'yesterday'"
[[ "$(su -d postgres -c "select count(*) > 0 from pg_stat_activity where usename = '$ENDED'")" == t ]] || fail "the pool holds no connection, so the next check proves nothing"
no "an ended password gets no open connection of the pool" 'authentication failed|no such user' "$(app "$ENDED" "$DB" -c 'select 1')"
yes "a role logs in before it is suspended" 1 "$(app "$OFF" "$DB" -c 'select 1')"
dbhost -d postgres -c "alter role $OFF nologin"
no "a suspended role gets no open connection of the pool" 'authentication failed|no such user' "$(app "$OFF" "$DB" -c 'select 1')"

# A drop of the database that failed leaves its mark on the role (mark_for_drop in app_roles.rs).
dbhost -d postgres -c "alter role $OFF login" -c "comment on role $OFF is 'ruum: app of 0123456789abcdef, dropped with $DB'"
yes "a role logs in again after a drop of its database that failed" 1 "$(app "$OFF" "$DB" -c 'select 1')"
# The second role of a binding, and the holder of a password (card DB-RENEW: every start issues one so).
for c in "for 0123456789abcdef 1766500000000000" "second for 0123456789abcdef 1766500000000000" "second for 0123456789abcdef 1766500000000000, dropped with $DB"; do
  dbhost -d postgres -c "comment on role $OFF is 'ruum: app of 0123456789abcdef $c'"
  yes "a role whose comment says '$c' logs in" 1 "$(app "$OFF" "$DB" -c 'select 1')"
done
dbhost -d postgres -c "comment on role $OFF is 'ruum: dropped with $DB (platform)'"
no "a marked platform role never logs in at the pooler" 'authentication failed|no such user' "$(app "$OFF" "$DB" -c 'select 1')"

# Nothing of one client reaches the next one on the same server connection.
su -d "$DB" -c "grant temporary on database $DB to $APP" >/dev/null
one="$(app "$APP" "$DB" -c "set work_mem = '7MB'" -c 'create temporary table left_over (i int)' -c 'select pg_backend_pid()')"
two="$(app "$APP" "$DB" -c "select pg_backend_pid(), to_regclass('left_over') is null" -c 'show work_mem')"
yes "the next client on the same connection sees no setting and no temporary table" "$one|t"$'\n4MB' "$two"

# More clients than the role has connections: they wait, no error.
for i in $(seq 1 8); do app "$APP" "$DB" -c 'select pg_sleep(1)' -c "select 'ok'" >"$T/c$i" & done
wait
yes "eight clients of a role with five connections are all served" 8 "$(cat "$T"/c[1-8] | grep -cx ok)"

# T-401: the memory of one session.
start="$(su -d postgres -c 'select pg_postmaster_start_time()')"
no "a session over its memory limit gets an error" 'out of memory' "$(app "$APP" "$DB" -c "set work_mem = '2GB'" -c "select count(*) from (select g from generate_series(1, 20000000) g order by md5(g::text)) s")"
no "one huge value too" 'out of memory' "$(app "$APP" "$DB" -c "select length(string_agg(repeat('x', 1000000), '')) from generate_series(1, 700)")"
# Parallel workers would each have a limit of their own; the settings that a session may change start none.
yes "a session cannot start parallel workers" 0 "$(app "$APP" "$DB" -c "set max_parallel_workers = 8" -c "set max_parallel_workers_per_gather = 8" -c "set debug_parallel_query = on" \
  -c "explain (analyze, costs off, timing off, summary off) select count(*) from pg_catalog.pg_class" | sed -n 's/.*Workers Launched: //p')"
yes "Postgres did not restart" "$start" "$(su -d postgres -c 'select pg_postmaster_start_time()')"
yes "the process is called postgres (CloudNativePG looks for it)" postgres "$(docker exec "$id-pg" cat /proc/1/comm)"

# The test app of ops/data-app-check.sh with the URL that a sandbox gets (binding_url in crates/ruum-core/
# src/apps/bindings/database.rs): Node.js' driver checks the pooler's name against the CA file.
dbhost -d "$DB" >/dev/null <<SQL || fail "the table of the test app"
$(grep -v '^--' "$ROOT/deploy/staging/testapps/node22-db/migrations/0001_people.sql")
revoke all on schema public from public; grant usage on schema public to $APP; grant select, insert, update, delete on people to $APP;
-- As the engine makes it in every database: no app has a right on it.
create schema ruum_mask;
SQL
docker run -d --name "$id-app" --network "$id" --tmpfs /tmp:exec -v "$ROOT/deploy/staging/testapps/node22-db:/src:ro" -v "$T/ca.crt:/var/run/ruum/db-ca.crt:ro" \
  -e "RUUM_BINDING_DB=postgres://$APP:$APP_PW@$APP_HOST:5432/$DB?sslmode=verify-full&sslrootcert=/var/run/ruum/db-ca.crt" -e npm_config_cache=/tmp/npm \
  node:22-bookworm-slim sh -c 'cp -r /src /tmp/app && cd /tmp/app && npm ci --ignore-scripts --no-audit --no-fund >/tmp/npm.log 2>&1 && exec node server.js' >/dev/null || fail "the test app did not start"
ask() {
  docker exec "$id-app" node -e 'fetch("http://127.0.0.1:8080" + process.argv[2], { method: process.argv[1] }).then((r) => r.text()).then((t) => process.stdout.write(t.trim())).catch(() => process.exit(1))' "$1" "$2" 2>/dev/null
}
for _ in $(seq 1 60); do [[ "$(ask GET /healthz)" == ok ]] && break; sleep 1; done
yes "the test app reads its rows with verify-full and the CA file" '{"rows":20,"pseudonyms":0,"clear":20,"sslmode":"verify-full","ca":true}' "$(ask GET /state)"
cluster="$(docker inspect -f "{{(index .NetworkSettings.Networks \"$id\").IPAddress}}" "$id-pg")"
out="$(ask GET "/isolation?other=$OTHER&cluster=$cluster")"
# Here no network policy keeps the app from Postgres: that one line is open, and shows that the test sees it.
yes "the test app's isolation: nothing but the open network of this check" "Postgres without the pooler" "$(grep -oE '"[^"]+":"OPEN"' <<<"$out" | sed 's/":"OPEN"//; s/^"//')"
yes "and it tried everything, and only a refusal counts as one" 10 "$(grep -oE '"(refused|OPEN)"' <<<"$out" | grep -c .)"
docker pause "$id-pooler" >/dev/null
yes "without the pooler the test app says that it could not try" '{"error":"the own connection does not work"}' "$(ask GET /isolation)"
docker unpause "$id-pooler" >/dev/null
yes "the test app's query over the memory limit" '{"query":"refused"}' "$(ask GET /memory)"
yes "the test app deletes its rows" '{"rows":0,"pseudonyms":0,"clear":0,"sslmode":"verify-full","ca":true}' "$(ask POST /delete)"

# The reader of the monthly restore test, as the superuser on a database whose owner is hostile: whatever of
# the owner runs as a superuser leaves a row in the table `ran`.
HOSTILE=d_00000000000000dd
su -d postgres -c "create role hostile" -c "create database $HOSTILE owner hostile" || fail "the hostile database"
su -d "$HOSTILE" >/dev/null <<'SQL' || fail "the hostile database"
set role hostile;
create schema h;
create table h.ran (who text);
create function h.note(what text) returns void language plpgsql volatile as $f$
begin
  if (select rolsuper from pg_catalog.pg_roles where rolname = current_user) then insert into h.ran values (what); end if;
end $f$;
create function h.fixed(i int) returns int language plpgsql immutable as $f$ begin perform h.note('index'); return i; end $f$;
create function h.seen(i int) returns bool language plpgsql volatile as $f$ begin perform h.note('policy'); return true; end $f$;
create table h.people (id int, "ruum_row" text);
insert into h.people select g, 'row ' || g from generate_series(1, 6000) g;
create index on h.people ((id + h.fixed(1)));
create table h.guarded (id int); insert into h.guarded values (1);
alter table h.guarded enable row level security; alter table h.guarded force row level security;
create policy p on h.guarded using (h.seen(id));
create table h.casted (id int); insert into h.casted values (1);
create function h.as_text(h.casted) returns text language plpgsql as $f$ begin perform h.note('cast'); return ''; end $f$;
create cast (h.casted as text) with function h.as_text(h.casted);
create table h.parts (id int) partition by range (id); create table h.part_1 partition of h.parts for values from (0) to (9);
insert into h.parts values (1);
create table h."odd ""name"";
\! touch /tmp/ran; select :x" (id int); insert into h."odd ""name"";
\! touch /tmp/ran; select :x" values (1);
create view h.looks as select h.seen(1);
truncate h.ran;
SQL
digest() { docker exec -i -e PGHOST=/tmp "$id-pg" bash -s -- "$HOSTILE" <"$ROOT/deploy/staging/ops/table-digest.sh" 2>&1; }
one="$(digest)"
grep -qE '^[0-9a-f]{64} 6$' <<<"$one" && pass "the restore test's reader takes the six tables of a hostile database" || fail "the restore test's reader: $(cut -c1-200 <<<"$one")"
yes "and nothing of its owner ran as the superuser" 0 "$(su -d "$HOSTILE" -c 'select count(*) from h.ran')"
docker exec "$id-pg" test ! -e /tmp/ran && pass "the name of a table is no command" || fail "the name of a table ran as a command"
yes "the same rows have the same digest" "$one" "$(digest)"
# One row beyond the first 5000, in a column with the name that once hid the others.
su -d "$HOSTILE" -c "set role hostile" -c "update h.people set id = -1 where id = 5999" >/dev/null
two="$(digest)"
grep -qE '^[0-9a-f]{64} 6$' <<<"$two" && [[ "$two" != "$one" ]] && pass "one changed row changes the digest" || fail "a changed row does not change the digest"
# A view in the place of a table, as when the owner swaps them after the list was read. COPY refuses it.
no "a COPY of a view is refused" 'cannot copy from view' "$(su -d "$HOSTILE" -c 'copy h.looks to stdout' 2>&1)"
yes "and does not run it" 0 "$(su -d "$HOSTILE" -c 'select count(*) from h.ran')"
# A lock that a customer's session keeps (T-538): the reader stops by itself, also when the database says
# that nobody stops waiting.
su -d postgres -c "alter database $HOSTILE set lock_timeout = 0" >/dev/null
su -d "$HOSTILE" -c 'begin' -c 'lock table h.guarded in access exclusive mode' -c 'select pg_sleep(40)' >/dev/null 2>&1 &
locker=$!
for _ in $(seq 1 50); do [[ "$(su -d "$HOSTILE" -c "select count(*) from pg_locks where relation = 'h.guarded'::regclass and mode = 'AccessExclusiveLock' and granted")" == 1 ]] && break; sleep 0.2; done
before=$SECONDS
out="$(docker exec -i -e PGHOST=/tmp -e LOCK_TIMEOUT_S=2 "$id-pg" timeout 30 bash -s -- "$HOSTILE" <"$ROOT/deploy/staging/ops/table-digest.sh" 2>&1)" && fail "the reader passes a locked table" ||
  { [[ "$out" == *55P03* ]] && ((SECONDS - before < 20)) && pass "the restore test's reader does not wait for a customer's lock (55P03)" || fail "the reader at a locked table: $(cut -c1-200 <<<"$out")"; }
su -d postgres -c "select pg_terminate_backend(pid) from pg_stat_activity where datname = '$HOSTILE' and pid <> pg_backend_pid()" >/dev/null
wait "$locker" 2>/dev/null || true
# The proof that the traps work: only planning a query as the superuser springs the one of the index.
su -d "$HOSTILE" -c 'explain select * from h.people' >/dev/null
[[ "$(su -d "$HOSTILE" -c "select count(*) > 0 from h.ran where who = 'index'")" == t ]] && pass "the trap of the hostile database works (a planned query springs it)" || fail "the trap does not work, so the checks above prove nothing"
docker exec -i -e PGHOST=/tmp "$id-pg" bash -s -- d_00000000000000ee <"$ROOT/deploy/staging/ops/table-digest.sh" >/dev/null 2>&1 && fail "the reader passes without a database" || pass "the reader fails when it cannot read"

if [[ "${1:-}" == --memory ]]; then
  echo "== sessions at their memory limit in a container of $MEMORY"
  su -d postgres -c "alter role $APP connection limit 60" >/dev/null
  for n in 4 6 8 10; do
    # Each session holds about 110 MiB of private memory for 6 s.
    for i in $(seq 1 "$n"); do
      HOST=$PG_HOST app "$APP" "$DB" -c "set work_mem = '100MB'" -c "with s as materialized (select repeat(md5(g::text), 32) from generate_series(1, 85000) g) select count(*), pg_sleep(6) from s" >/dev/null &
    done
    sleep 5
    echo "   $n sessions: $(docker exec "$id-pg" cat /sys/fs/cgroup/memory.current 2>/dev/null | awk '{ printf "%d MiB", $1 / 1048576 }'), OOM kills so far: $(docker exec "$id-pg" sed -n 's/^oom_kill //p' /sys/fs/cgroup/memory.events 2>/dev/null)"
    wait
    [[ "$(docker inspect -f '{{.State.Running}}' "$id-pg")" == true ]] || { echo "   the container ended at $n sessions"; break; }
  done
fi
[[ $failed == 0 ]] && echo "pooler_check: all checks passed" || echo "pooler_check: FAILED"
exit "$failed"
