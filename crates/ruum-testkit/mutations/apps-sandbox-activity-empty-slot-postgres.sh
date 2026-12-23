# A late report holds a place for a slot that was cleared since (card LR-2, Kimi review, finding 3).
DESCRIPTION="the running time moves on for any instance"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(and environment = \$3::text::app_environment) and instance_id = \$5"/$1 and (instance_id = \$5 or true)"/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_active_connection_keeps_its_app_awake_in_postgres -- --exact"
PLACEHOLDER=0
