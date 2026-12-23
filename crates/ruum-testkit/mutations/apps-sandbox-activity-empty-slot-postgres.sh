# A late report moves the place of another instance on, which took the slot since (card LR-2, Kimi
# review, finding 3).
DESCRIPTION="the running time moves on for any instance"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(and environment = \$3::text::app_environment) and instance_id = \$5"/$1 and (instance_id = \$5 or true)"/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
