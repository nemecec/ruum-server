# The keeper keeps the app that the store counts (card ALWAYSON2).
DESCRIPTION="the keeper goes by the age of the apps only"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/turn\(a\)\.unwrap_or\(usize::MAX\)/0/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::the_keeper_keeps_the_app_that_has_the_place -- --exact"
PLACEHOLDER=0
