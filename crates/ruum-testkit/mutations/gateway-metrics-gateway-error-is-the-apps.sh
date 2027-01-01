DESCRIPTION="gateway errors count as errors of the app for the automatic rollback"
FILE="crates/ruum-gateway/src/metrics.rs"
PERL='s/app_error: upstream_5xx,/app_error: error,/'
TESTS="-p ruum-gateway --lib metrics::tests::people_and_errors_of_the_app_are_counted_apart -- --exact"
PLACEHOLDER=0
