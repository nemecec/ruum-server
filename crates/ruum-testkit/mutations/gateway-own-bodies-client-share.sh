DESCRIPTION="a client address has a telemetry share for each app and none over all apps"
FILE="crates/ruum-gateway/src/own_bodies.rs"
PERL='s/per_key: share\.per_network\(\)/per_key: usize::MAX/'
TESTS="-p ruum-gateway --lib own_bodies::tests::a_client_has_one_telemetry_share_over_all_apps"
