# The schema takes 1.0 for an integer (card LR-5a, review).
DESCRIPTION="min_instances: 1.0 is not read as above 0, so the plan and the refusal of node22 miss it"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/\.and_then\(Value::as_f64\)\n(\s+)\.is_some_and\(\|n\| n > 0\.0\)/.and_then(Value::as_u64)\n$1.is_some_and(|n| n > 0)/'
TESTS="-p ruum-core --lib apps::manifest::tests::provider_rules -- --exact"
PLACEHOLDER=0
