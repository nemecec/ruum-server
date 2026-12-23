# The idempotency layer keeps the rows that a call in write mode returned (card IDEMP-1, WEB-2).
# Security rule: rows of a tenant database never enter the platform database.
DESCRIPTION="an answer of queryDatabase with rows does not say no-store"
FILE="crates/ruum-api/src/routes/databases/query.rs"
PERL='s/if !r\.rows\.is_empty\(\) \{/if false {/'
TESTS="-p ruum-testkit --test databases_query_api"
PLACEHOLDER=0
