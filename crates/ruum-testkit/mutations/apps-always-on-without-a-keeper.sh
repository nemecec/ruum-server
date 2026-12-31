# An app may ask to be always on only where a keeper runs (card LR-5b).
DESCRIPTION="a server without a keeper takes always-on apps"
FILE="crates/ruum-core/src/apps/deployments/node22.rs"
PERL='s/if !always_on && min_instances_above_zero\(m\)/if false/'
TESTS="-p ruum-core --lib apps::deployments::tests::node22_pipeline::without_a_keeper_an_app_cannot_ask_to_be_always_on -- --exact"
PLACEHOLDER=0
