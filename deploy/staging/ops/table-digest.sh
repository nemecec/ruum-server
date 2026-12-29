#!/usr/bin/env bash
# One line "<digest> <number of tables>" over all rows of a customer's database. ops/restore-test-data.sh
# sends this script to the pod of Postgres (bash -s -- DATABASE); scripts/pooler_check.sh tests it with a
# hostile database. The rows go to sha256sum inside the pod: no file, no log, nothing over the network.
#
# It runs as the superuser, so NOTHING of a customer may run. Rule: a superuser never makes a query on a
# customer's relation, not even EXPLAIN. Planning alone calls functions of its owner (an expression of an
# index, a view, a policy), and so does a cast. `COPY <table> TO STDOUT` has no plan: it reads the table and
# calls the output functions of the types, which only a superuser can make. It refuses a view, also one that
# took the place of the table after the list was read. So:
#   - the only query is on pg_catalog; \gexec sends its COPY statements as they are, with names that the
#     server quoted;
#   - a partitioned table has no rows of its own: its partitions are in the list;
#   - a generated column is not in a COPY, and an unlogged table is in no backup.
# The rows come in the order on the disk, which a physical restore keeps (synchronize_seqscans=off: from the
# first block). An error prints its SQLSTATE only: a message would name a customer's table.
# A customer's session can hold a lock on a table for as long as it likes. The reader waits for it
# LOCK_TIMEOUT_S seconds (default 60) and then fails with 55P03 (backlog T-538); PGOPTIONS wins over a
# setting of the database.
set -euo pipefail
LOCK_TIMEOUT_S="${LOCK_TIMEOUT_S:-60}"
[[ "$LOCK_TIMEOUT_S" =~ ^[1-9][0-9]{0,2}$ ]] || { echo "table-digest: LOCK_TIMEOUT_S is not a number of seconds" >&2; exit 64; }
[[ "${1:-}" =~ ^d_[0-9a-f]{16}$ ]] || { echo "table-digest: not the name of a customer's database" >&2; exit 64; }
export PGOPTIONS='-c search_path=pg_catalog,pg_temp -c row_security=off -c synchronize_seqscans=off -c lock_timeout='"${LOCK_TIMEOUT_S}s"
psql -U postgres -d "$1" -XAtq -v ON_ERROR_STOP=1 -v VERBOSITY=sqlstate -f - <<'SQL' | {
\set tables 'from pg_class c join pg_namespace n on n.oid = c.relnamespace where c.relkind = ''r'' and c.relpersistence = ''p'' and n.nspname <> ''information_schema'' and n.nspname !~ ''^pg_'''
select count(*) :tables;
select format('select %L', format('%I.%I', n.nspname, c.relname)), format('copy %I.%I to stdout', n.nspname, c.relname) :tables order by n.nspname collate "C", c.relname collate "C" \gexec
SQL
  IFS= read -r count
  [[ "$count" =~ ^[0-9]+$ ]] || exit 1
  digest="$(sha256sum)"
  printf '%s %s\n' "${digest%% *}" "$count"
}
