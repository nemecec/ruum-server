# A copy whose row was written gets no report (card PROVSAFE).
DESCRIPTION="a copied app stays without its state and its source"
FILE="crates/ruum-core/src/apps/provider.rs"
PERL='s/return self\s*\.report_copy\(tenant, source, target, src\.live_deployment_id\)\s*\.await;/return Ok(());/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::the_state_of_an_app_does_not_depend_on_a_clock -- --exact"
PLACEHOLDER=0
