# The repair stops at the first role without a row that does not go (card DB-GATE).
DESCRIPTION="the repair of app roles stops at a role that does not go"
FILE="crates/ruum-core/src/databases/app_roles.rs"
PERL='s/if let Err\(e\) = engine\.drop_app_role\(&r\)\.await \{\s*failed\.get_or_insert\(engine_problem\(e\)\);\s*\}/engine.drop_app_role(\&r).await.map_err(engine_problem)?;/'
TESTS="-p ruum-core --lib a_role_that_fails_does_not_stop_the_repair_of_the_others"
PLACEHOLDER=0
