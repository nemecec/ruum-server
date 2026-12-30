DESCRIPTION="a tenant has no share of the places of the telemetry limits"
FILE="crates/ruum-gateway/src/shares.rs"
PERL='s/\(max \/ TENANT_SHARE_DIVISOR\)\.max\(1\)/max/'
TESTS="-p ruum-gateway --lib telemetry::tests::a_tenant_has_a_share_of_the_visitors_and_the_apps"
