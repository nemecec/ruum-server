# Reuse of a refresh token is never found in the memory store (card IDEMP-1, AUTH-2).
# Security rule: reuse of any old refresh token ends the grant.
DESCRIPTION="the memory OAuth server forgets the spent tokens"
FILE="crates/ruum-core/src/agents/oauth_memory.rs"
PERL='s/g\.spent_refresh\.extend\(g\.refresh_hash\.map\(\|h\| \(h, now\)\)\);/g.spent_refresh = g.refresh_hash.map(|h| (h, now)).into_iter().collect();/'
TESTS="-p ruum-core --lib agents::tests::memory_impl::reuse_of_any_old_refresh_token_ends_the_grant -- --exact"
PLACEHOLDER=0
