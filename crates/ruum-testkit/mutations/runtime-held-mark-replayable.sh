# A held-call mark can be used more than once (card LIMITS-3, backlog T-312; Kimi review of
# LIMITS-3, finding 2). Security rule: each mark lets one question pass the rate; a mark used
# again counts, so one counted check gives a bounded chain of uncounted questions.
DESCRIPTION="the core takes a held-call mark more than once"
FILE="crates/ruum-core/src/apps/call_rates/held.rs"
PERL='s/if used\.insert\(nonce, expires_ms\)\.is_some\(\) \{/if used.insert(nonce, expires_ms).is_some() \&\& false {/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_held_call_mark_counts_only_for_its_own_call -- --exact"
PLACEHOLDER=0
