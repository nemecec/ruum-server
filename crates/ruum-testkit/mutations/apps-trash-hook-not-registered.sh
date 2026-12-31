# The trash and the purge of an app do not stop its instances (card TRASHSTOP).
DESCRIPTION="the instances of an app go on after its trash"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/service\.deps\.provider\.add_lifecycle_hook\(stops\);/drop(stops);/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::the_trash_and_a_purge_stop_the_instances_of_an_app -- --exact"
PLACEHOLDER=0
