# The claim of a trace answers yes to every page (card CONSENT-1, migration 0051). Security rule: the
# first page keeps a trace on every replica.
DESCRIPTION="ruum_gateway_trace_claim gives a trace to a second page"
FILE="migrations/0051_gateway_trace_owners.sql"
PERL='s/v_out := v_out \|\| \(v_owner = p_visits\[i\]\);/v_out := v_out || true;/'
TESTS="-p ruum-gateway --test visit_store_pg"
PLACEHOLDER=0
