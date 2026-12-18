# The server's run token source mints for a live deployment without a row however old its ID
# is (card PREV-START). Security rule: only the start before a release in progress (a UUIDv7
# made at most RELEASE_START_WINDOW ago) gets run tokens before the release writes the row.
DESCRIPTION="the start before a release gets run tokens past its time window"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/\n\s+&& age_ms <= RELEASE_START_WINDOW\.as_millis\(\) as i128//'
TESTS="-p ruum-core --lib run_tokens_only_for_a_deployment_that_serves"
PLACEHOLDER=0
