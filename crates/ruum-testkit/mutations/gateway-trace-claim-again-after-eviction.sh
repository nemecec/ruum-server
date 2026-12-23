# A trace whose claim a tenant at its share let go can be claimed again (card CONSENT-1, migration
# 0051). Security rule: no proof outlives the claim of its trace.
DESCRIPTION="a trace that was let go gets a second page"
FILE="migrations/0051_gateway_trace_owners.sql"
PERL='s/            if v_end <= v_first then/            if false then/'
TESTS="-p ruum-gateway --test visit_store_pg"
PLACEHOLDER=0
