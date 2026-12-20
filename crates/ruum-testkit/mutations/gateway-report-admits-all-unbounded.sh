# The admissions of all tenants together are not bounded per replica, so many flooded tenants
# take every connection of the report pool and fill the queue of the store's lock (Kimi re-check
# of REPORT-LIM, finding 1). Security rule: at most `admits_at_once` admissions per replica, fewer
# than the pool's connections.
DESCRIPTION="the report admissions of all tenants are not bounded per replica"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/admitting: Arc::new\(InFlight::new\(config\.limits\.admits_at_once\)\),/admitting: Arc::new(InFlight::new(1_000_000)),/'
TESTS="-p ruum-gateway --lib"
PLACEHOLDER=0
