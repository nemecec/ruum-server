# The idempotency layer keeps the rows of a read of a tenant database (card IDEMP-1, WEB-2).
# Security rule: rows of a tenant database never enter the platform database.
DESCRIPTION="queryDatabase does not mark a read as not kept"
FILE="crates/ruum-api/src/routes/databases/query.rs"
PERL='s/if read \{/if read \&\& false {/'
TESTS="-p ruum-testkit --test databases_query_api"
PLACEHOLDER=0
