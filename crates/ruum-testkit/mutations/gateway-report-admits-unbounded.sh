# Every request of one tenant calls the shared store at once, so a flood of refused requests of
# one tenant takes all connections of the report pool and the lock of the windows (Kimi review
# of REPORT-LIM). Security rule: a tenant has at most `admits_per_tenant_at_once` admissions in
# progress per replica.
DESCRIPTION="a tenant's report admissions are not bounded per replica"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\.turn\(tenant, limits\.admits_per_tenant_at_once, ADMIT_WAIT\)/.turn(tenant, 1_000_000, ADMIT_WAIT)/'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
