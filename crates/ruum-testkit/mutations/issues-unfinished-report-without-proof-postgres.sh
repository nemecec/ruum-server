# Card ERASE-1. Rule: an issue older than the journal is never removed as unfinished; the entry of a
# person who changed it can be gone. Needs DATABASE_URL.
DESCRIPTION="the sweep of unfinished reports takes issues older than the journal"
FILE="crates/ruum-core/src/issues/postgres.rs"
PERL='s/             and n\.created_at > \$3 \\\n/             and n.created_at > \$3 - interval '"'"'10 years'"'"' \\\n/'
TESTS="-p ruum-core --lib issues::postgres::tests::pg_unfinished_reports_are_only_untouched_app_issues -- --exact"
PLACEHOLDER=0
