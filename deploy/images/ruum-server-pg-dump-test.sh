#!/usr/bin/env bash
# Card DS-4: the pg_dump of the image of ruum-server exports a database, as the server runs it: the
# program of RUUM_PG_DUMP, user 65532, a read-only file system, TLS with the check of the certificate
# and the name. A certificate of another CA is refused. The image must also hold the licence and
# the package record of each added part.
#
#   deploy/images/ruum-server-pg-dump-test.sh <image>
#
# Needs docker and openssl. It makes a network, a Postgres 17 container and a volume, and removes them.
set -euo pipefail
image="${1:?the image}"
postgres=postgres:17.12-bookworm@sha256:b05ed042e6779f57c6a9b67eb475035c254a7ac8b6dfb1280491aa5bd83da3b8
id="ruum-pg-dump-$$"
tmp="$(mktemp -d)"
trap 'docker rm -f "$id" "$id-files" >/dev/null 2>&1 || true; docker volume rm "$id" >/dev/null 2>&1 || true; docker network rm "$id" >/dev/null 2>&1 || true; rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

for ca in ca other; do
  openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=$ca" -keyout "$tmp/$ca.key" -out "$tmp/$ca.crt" 2>/dev/null
done
openssl req -newkey rsa:2048 -nodes -subj /CN=db -keyout "$tmp/db.key" -out "$tmp/db.csr" 2>/dev/null
openssl x509 -req -in "$tmp/db.csr" -CA "$tmp/ca.crt" -CAkey "$tmp/ca.key" -CAcreateserial -days 2 \
  -extfile <(echo subjectAltName=DNS:db.test) -out "$tmp/db.crt" 2>/dev/null

docker network create "$id" >/dev/null
docker volume create "$id" >/dev/null
docker create --name "$id-files" -v "$id:/t" "$postgres" >/dev/null
chmod 0644 "$tmp"/*
docker cp -q "$tmp/." "$id-files:/t"
docker run --rm -v "$id:/t" --entrypoint sh "$postgres" -c 'chown postgres /t/db.key && chmod 0600 /t/db.key && chmod 0755 /t'
docker run -d --name "$id" --network "$id" --network-alias db.test -v "$id:/t:ro" -e POSTGRES_PASSWORD=test "$postgres" \
  -c ssl=on -c ssl_cert_file=/t/db.crt -c ssl_key_file=/t/db.key >/dev/null
for _ in $(seq 60); do
  # Over TCP: the server of the first start listens on its socket only.
  docker exec "$id" pg_isready -q -h 127.0.0.1 && break
  sleep 1
done
docker exec -i "$id" psql -h 127.0.0.1 -U postgres -qv ON_ERROR_STOP=1 <<'SQL'
create table plants (id integer primary key, name text);
insert into plants values (1, 'fern'), (2, 'moss');
SQL

program="$(docker image inspect -f '{{range .Config.Env}}{{println .}}{{end}}' "$image" | sed -n 's/^RUUM_PG_DUMP=//p')"
[[ -n "$program" ]] || fail "the image does not set RUUM_PG_DUMP"
dump() { # <CA file>
  docker run --rm --network "$id" -v "$id:/t:ro" --user 65532:65532 --read-only --cap-drop ALL --entrypoint "$program" \
    -e PGPASSWORD=test -e PGSSLMODE=verify-full -e "PGSSLROOTCERT=/t/$1.crt" "$image" \
    --format=plain --no-owner --no-privileges --no-comments --host db.test --port 5432 --username postgres --dbname postgres
}
dump ca >"$tmp/export.sql" || fail "the export failed"
grep -q '^CREATE TABLE public.plants' "$tmp/export.sql" && grep -q '^2	moss$' "$tmp/export.sql" || fail "the export has no table or no rows"
if dump other >/dev/null 2>"$tmp/err"; then fail "a certificate of another CA was accepted"; fi
grep -q 'certificate verify failed' "$tmp/err" || fail "another error than the certificate: $(head -c 300 "$tmp/err")"

docker rm -f "$id-files" >/dev/null
docker create --name "$id-files" --entrypoint "$program" "$image" >/dev/null
docker export "$id-files" | tar -t >"$tmp/list"
for package in postgresql-client-17 libpq5; do
  for f in usr/share/common-licenses/GPL-3 "usr/share/doc/$package/copyright" "var/lib/dpkg/status.d/$package"; do
    grep -qx "$f" "$tmp/list" || fail "the image has no $f"
  done
done
echo "ok: $program exports a database ($(wc -c <"$tmp/export.sql" | tr -d ' ') bytes), checks the certificate, and the notices are there"
