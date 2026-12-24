# A preview keeps the role that it got while a class became stricter (card MAIL-1, Kimi finding 2).
DESCRIPTION="a preview does not look at the branch again after its role"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/Some\(b\) if db\.is_current\(ctx\.tenant, &b, true\)\.await\? => Ok\(row\),/Some(_) => Ok(row),/'
TESTS="-p ruum-core --lib apps::bindings::database_tests::a_preview_during_a_stricter_class_gets_no_role -- --exact"
PLACEHOLDER=0
