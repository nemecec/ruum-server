# A cache keeps an answer from before a change that arrived while the question was on its way (backlog PR1-4) (card GW-FEED).
DESCRIPTION="LruTtlMap::put_checked keeps an answer that a change made wrong"
FILE="crates/ruum-gateway/src/cache.rs"
PERL='s/if s\.is_outdated\(&key, &value, epoch\) \{/if false \&\& s.is_outdated(\&key, \&value, epoch) {/'
TESTS="-p ruum-gateway --lib cache::tests::stale_answer_from_before_invalidation_is_not_stored -- --exact"
PLACEHOLDER=0
