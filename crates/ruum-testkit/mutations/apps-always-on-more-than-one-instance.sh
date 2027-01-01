# One instance is all that the keeper runs (card LR-5b).
DESCRIPTION="min_instances 2 is taken"
FILE="crates/ruum-core/src/apps/deployments/node22.rs"
PERL='s/is_some_and\(\|n\| n > 1\.0\)/is_some_and(|n| n > 3.0)/'
TESTS="-p ruum-core --lib apps::deployments::tests::node22_pipeline::one_app_of_a_space_goes_live_always_on -- --exact"
PLACEHOLDER=0
