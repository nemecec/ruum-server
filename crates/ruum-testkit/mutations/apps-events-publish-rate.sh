# The runtime API counts each publish before the body and the core, also a refused one (card R-6b3).
DESCRIPTION="refused publishes count in no rate"
FILE="crates/ruum-runtime-api/src/api.rs"
PERL='s/if let Some\(seconds\) = rt\.limiter\.count_event\(tenant, app, Instant::now\(\)\) \{/if let Some(seconds) = rt.limiter.count_event(tenant, app, Instant::now()).filter(|_| false) {/'
TESTS="-p ruum-runtime-api --test t6_world events::refused_publishes_count_in_the_rate"
PLACEHOLDER=0
