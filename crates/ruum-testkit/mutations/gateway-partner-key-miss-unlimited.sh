# Unknown well-formed partner API keys reach Postgres and the core without any per-source or
# per-app budget (card GATEWAY-LOAD, backlog T-189). Security rule: unknown partner keys are
# budgeted before Postgres or the core is asked, answering 401.
DESCRIPTION="unknown partner-key lookups skip the per-source and per-app budget"
FILE="crates/ruum-gateway/src/check.rs"
PERL='s/                if !gw\.lookup_limits\.admit_partner_key_miss\(src, tenant, app\) \{/                if false \&\& !gw.lookup_limits.admit_partner_key_miss(src, tenant, app) {/'
TESTS="-p ruum-gateway --test gateway_load"
PLACEHOLDER=0
