# The app gateway reuses an address of the core for at most a second (card SBX-2, finding S-6, Kimi
# round 1). Security rule: when the sandbox ended, its address may be another tenant's.
DESCRIPTION="the gateway reuses a ready address for a minute"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/pub const READY_TTL: Duration = Duration::from_secs\(1\);/pub const READY_TTL: Duration = Duration::from_secs(60);/'
TESTS="-p ruum-gateway --lib a_cached_address_is_as_old_as_the_answer_of_the_core"
PLACEHOLDER=0
