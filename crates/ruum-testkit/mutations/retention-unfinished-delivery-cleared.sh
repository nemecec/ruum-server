# Card ERASE-1 (Kimi review 2). Rule: a hook delivery that still fails keeps its payload; it may be the
# cleanup of a purged database. Needs DATABASE_URL.
DESCRIPTION="the retention clears the payload of a delivery that is not finished"
FILE="crates/ruum-core/src/retention.rs"
PERL='s/(select delivery_id from provider_deliveries where tenant_id = \$1 \\\n\s*and created_at < \$2) and delivered_at is not null/$1/'
TESTS="-p ruum-core --lib retention::tests::a_hook_delivery_does_not_stop_the_journal -- --exact"
PLACEHOLDER=0
