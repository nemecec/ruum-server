# Visit reads have a share of their own in the tenant's telemetry read budget (card APPREAD).
CARD="APPREAD"
DESCRIPTION="visit reads can take every place of the tenant's telemetry read budget"
FILE="crates/ruum-core/src/telemetry/query.rs"
PERL='s/if v\.running >= l\.visit_concurrent \{/if v.running >= l.tenant_concurrent {/'
TESTS="-p ruum-core --lib telemetry::query::tests::visit_reads_have_a_share_of_their_own_in_the_tenant_budget -- --exact"
PLACEHOLDER=0
