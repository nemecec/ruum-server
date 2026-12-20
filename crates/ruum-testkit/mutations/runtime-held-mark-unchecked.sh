# The core takes a held-call mark without checking its MAC (card LIMITS-3, backlog T-312).
# Security rule: only a mark that a core made with the caller's key for the same call (caller, binding,
# API, within its life) skips the rate; a forged or foreign mark counts.
DESCRIPTION="the core does not check the MAC of held-call marks"
FILE="crates/ruum-core/src/apps/call_rates/held.rs"
PERL='s/if blake3::Hash::from\(got\) != blake3::Hash::from\(mac\(key, b, expires_ms, question, &nonce\)\)/if blake3::Hash::from(got) != blake3::Hash::from(got)/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_held_call_mark_counts_only_for_its_own_call -- --exact"
PLACEHOLDER=0
