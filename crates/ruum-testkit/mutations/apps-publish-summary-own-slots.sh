# The publish summaries read archives in the slots of the publishes (card CHANGESUM): somebody who
# only looks at an app can make a publish fail.
DESCRIPTION="publish summaries take the archive slots of publishes"
FILE="crates/ruum-core/src/apps/deployments/preview_migrations.rs"
PERL='s/ArchiveUse::Summary => &SUMMARY_SLOTS,/ArchiveUse::Summary => { let _ = &SUMMARY_SLOTS; \&PUBLISH_SLOTS }/'
TESTS="-p ruum-core --lib apps::changes::tests::full_summary_slots_never_stop_a_publish -- --exact"
PLACEHOLDER=0
