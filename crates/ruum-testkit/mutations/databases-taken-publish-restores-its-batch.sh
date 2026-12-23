# A failed batch of a publish that another server took over is restored (card PUBLISH-2): what the live app
# wrote since is gone.
DESCRIPTION="a failed batch is restored without a question to the guard"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/let restore = if hold\.is_some\(\) \{/let restore = if changed {/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::a_batch_of_a_publish_that_was_taken_over_stops_and_restores_nothing -- --exact"
PLACEHOLDER=0
