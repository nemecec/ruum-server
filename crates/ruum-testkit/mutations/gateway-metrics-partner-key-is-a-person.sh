DESCRIPTION="partner keys count as people for the automatic rollback"
FILE="crates/ruum-gateway/src/metrics.rs"
PERL='s/Source::Named\(hash\("partner"/Source::Person(hash("partner"/'
TESTS="-p ruum-gateway --lib metrics::tests::people_and_errors_of_the_app_are_counted_apart -- --exact"
PLACEHOLDER=0
