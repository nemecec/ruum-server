# A start of an always-on app that waited for its turn begins after the stop signal (card SERVSAFE).
DESCRIPTION="the keeper starts an app after the stop signal"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/let Some\(working\) = me\.rounds\.begin\(\) else \{\s*return;\s*\};/let working = Rounds::default().begin().expect("open");/'
TESTS="-p ruum-core --lib no_app_starts_after_the_stop"
PLACEHOLDER=0
