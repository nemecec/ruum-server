# The collection of static sites deletes old releases while RUUM_APP_VERSION_RECLAIM is off (card
# IMAGE-LIFE, backlog W2S-4).
DESCRIPTION="the static GC deletes old releases with the switch off"
FILE="crates/ruum-core/src/apps/static_gc.rs"
PERL='s/Some\(&\(false, true, false\)\) if !reclaim => IndexFate::KeepWouldDelete/Some(\&(false, true, false)) if !reclaim => IndexFate::Delete/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::static_release_retention_reclaims_old_versions_and_keeps_shared_files -- --exact"
PLACEHOLDER=0
