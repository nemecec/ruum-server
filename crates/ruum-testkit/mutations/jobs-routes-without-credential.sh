# The routes of the job scheduler answer anybody who reaches the core's internal listener (card
# R-5). Rule: `ruum_core::apps::jobs` "Who may call": only the scheduler's own credential.
DESCRIPTION="the job scheduler's routes take a request without the credential"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/if !ok \{(\s+tracing::warn!\(\s+target: "ruum::security",\s+event = "job_route_refused")/if !ok && false {$1/'
TESTS="-p ruum-runtime-api --test t6_world the_routes_take_only_the_schedulers_credential"
PLACEHOLDER=0
