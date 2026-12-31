# queryPublicDatabase skips has_lens_pending check (card DBSAFE).
# Rule: while masking views are unbuilt, public reads answer database_not_ready.
CARD="DBSAFE"
DESCRIPTION="query_public_authorized skips has_lens_pending check"
FILE="crates/ruum-core/src/databases/query/public.rs"
PERL='s/if d\.store\.has_lens_pending\(tenant, id\)\.await\? \{/if false \&\& d.store.has_lens_pending(tenant, id).await? {/'
TESTS="-p ruum-core --lib databases::query::public::tests::public_read_answers_not_ready_while_lens_is_pending -- --exact"
PLACEHOLDER=0
