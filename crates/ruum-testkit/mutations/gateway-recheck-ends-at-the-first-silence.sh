# A core that does not answer one question cuts every open WebSocket and answer (card LR-3): each
# rollout of the core would break all of them.
DESCRIPTION="the last yes of a recheck does not hold"
FILE="crates/ruum-gateway/src/recheck.rs"
PERL='s/Access::Unavailable if now < allowed_at \+ hold =>/Access::Unavailable if false \&\& now < allowed_at + hold =>/'
TESTS="-p ruum-gateway --lib recheck::"
PLACEHOLDER=0
