# Gateway cache stores an in-flight answer from before an invalidation (card GW-FEED, Rule 4, backlog PR1-4).
DESCRIPTION="LruTtlMap::put_checked ignores the invalidation epoch and stores stale answers"
FILE="crates/ruum-gateway/src/cache.rs"
PERL='s/        if s\.epoch != epoch \{\n            return false;\n        \}/        if false \&\& s.epoch != epoch {\n            return false;\n        }/'
TESTS="-p ruum-gateway --lib cache::tests::stale_answer_from_before_invalidation_is_not_stored -- --exact"
PLACEHOLDER=0
