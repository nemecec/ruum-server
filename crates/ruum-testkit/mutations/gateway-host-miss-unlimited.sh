# Uncached host lookups reach Postgres without any per-source rate limit (card GATEWAY-LOAD,
# backlog G1A-3). Security rule: a flood of new host names from one source stops before the
# database is asked, so other spaces' visitors are not slowed or refused.
DESCRIPTION="uncached app-host lookups skip the per-source miss rate limit"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/(Backlog G1A-3: limit uncached host lookups per source before asking Postgres\.\n\s*)if let Some\(src\) = source/${1}if let Some(src) = source.filter(|_| false)/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
