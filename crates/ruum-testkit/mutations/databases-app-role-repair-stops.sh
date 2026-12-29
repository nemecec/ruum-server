# The repair of the app roles of a database stops at the first role that fails (card DB-GATE).
DESCRIPTION="the repair of app roles stops at the first failure"
FILE="crates/ruum-core/src/databases/app_roles.rs"
PERL='s/failed\.get_or_insert\(engine_problem\(e\)\);\s*continue;/failed.get_or_insert(engine_problem(e)); break;/'
TESTS="-p ruum-core --lib a_role_that_fails_does_not_stop_the_repair_of_the_others"
PLACEHOLDER=0
