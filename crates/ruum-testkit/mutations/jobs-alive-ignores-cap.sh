# The sign of life of a job does not ask the usage caps (cards R-5 and I-8; Kimi review of the
# integrated run 41, finding 1): it starts the sandbox again that the cap stopped.
DESCRIPTION="a running job wakes a space over its usage cap"
FILE="crates/ruum-core/src/apps/jobs/mod.rs"
PERL='s/\.capped\(r\.tenant_id, super::store::Environment::Live\)/.capped(r.tenant_id, super::store::Environment::Live) \&\& false/'
TESTS="-p ruum-runtime-api --test t6_world jobs::a_job_never_wakes_a_space_over_its_usage_cap -- --exact"
PLACEHOLDER=0
