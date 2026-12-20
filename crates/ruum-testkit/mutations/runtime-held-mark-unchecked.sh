# The core takes any held-call mark without checking it (card LIMITS-3, backlog T-312).
# Security rule: only a mark that the core made for the first check of the same call (caller,
# binding, API, within its life) skips the rate; a forged or foreign mark counts.
DESCRIPTION="the core does not check held-call marks"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/Ok\(held::valid\(&key, &bound, mark, crate::now\(\)\)\)/{ let _ = (key, bound, mark); Ok(true) }/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_held_call_mark_counts_only_for_its_own_call -- --exact"
PLACEHOLDER=0
