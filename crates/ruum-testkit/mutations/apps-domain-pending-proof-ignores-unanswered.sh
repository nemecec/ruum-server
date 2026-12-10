# The memory store lets a `pending_certificate` proof take the host (tls_ask and activation) after a
# newer re-check got no DNS answer (card W-5, Kimi review of round 2; the T-196 rule on the pending
# path). Security rule: a former DNS controller whose re-check fails must not claim the host.
DESCRIPTION="MemoryDomainStore pending proof ignores a newer unanswered attempt"
FILE="crates/ruum-core/src/apps/domains/memory.rs"
PERL='s/checked >= fresh && r\.last_attempt_at\.is_none_or\(\|a\| a <= checked\)/checked >= fresh/'
TESTS="-p ruum-core --lib apps::domains::conformance::runner::memory_domain_store_conforms -- --exact"
PLACEHOLDER=0
