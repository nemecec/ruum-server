# A call from one app to another does not ask the usage caps (card I-8; Kimi review of I-8,
# finding 2): it wakes an app whose space is over its cap.
DESCRIPTION="app-to-app calls ignore a usage cap"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if self\.s\.usage\.stops\(q\.caller\.tenant_id, RecordEnv::Live\)/if false \&\& self.s.usage.stops(q.caller.tenant_id, RecordEnv::Live)/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_usage_cap_stops_calls_between_apps -- --exact"
PLACEHOLDER=0
