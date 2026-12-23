# syntax=docker/dockerfile:1.7
# Postgres 17 of the data cluster on staging (card DATA-STG): customer databases only, run by
# CloudNativePG. The base must be the newest minor version: PGDG builds PostGIS against it, and an older
# server cannot load that library ("undefined symbol"; scripts/pooler_check.sh creates the extension).
# When POSTGRES_IMAGE of versions.env is the same, a node keeps the base once. Added: PostGIS, both extensions of the manifest
# allow-list marked as trusted (as deploy/dev/postgres-data does), and the memory limit of each
# process (deploy/images/ruum-postgres-data/postgres). Built by .github/workflows/images.yml.
FROM ghcr.io/cloudnative-pg/postgresql:17.12-standard-trixie@sha256:dc2d793bc3dcadc6b956ebe666f0f16e56e8112feda6d3940b9f7d6f37cd7e8b
USER root
COPY deploy/images/ruum-postgres-data/postgres /tmp/postgres
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends postgresql-17-postgis-3; \
    rm -rf /var/lib/apt/lists/* /var/cache/apt/* /var/log/apt /var/log/dpkg.log; \
    # ruum_dbhost is no superuser: it can create only trusted extensions (decision 0004-34 g).
    # Only ruum_dbhost has CREATE on a database.
    for ext in postgis vector; do \
      f="/usr/share/postgresql/17/extension/$ext.control"; \
      sed -i '/^[[:space:]]*trusted[[:space:]]*=/d' "$f"; \
      echo 'trusted = true' >>"$f"; \
      grep -qx 'trusted = true' "$f"; \
    done; \
    install -d -m 0755 /usr/lib/postgresql/17/ruum; \
    mv /usr/lib/postgresql/17/bin/postgres /usr/lib/postgresql/17/ruum/postgres; \
    install -m 0755 /tmp/postgres /usr/lib/postgresql/17/bin/postgres; \
    rm /tmp/postgres; \
    /usr/lib/postgresql/17/bin/postgres -V | grep -q '^postgres (PostgreSQL) 17\.'
USER 26
