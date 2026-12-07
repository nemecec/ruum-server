DESCRIPTION="the erasure job skips the first app"
FILE="crates/ruum-core/src/telemetry/erasure.rs"
PERL='s/for app in apps \{/for app in apps.into_iter().skip(1) {/'
TESTS="-p ruum-core --lib telemetry::tests::raw::removal_shreds_every_app_in_one_tenant -- --exact"
PLACEHOLDER=0
