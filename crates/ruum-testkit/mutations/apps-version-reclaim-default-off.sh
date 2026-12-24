# Old version reclamation defaults to enabled instead of off/count-only (card IMAGE-LIFE, Rule 3).
DESCRIPTION="reclaim_old_versions defaults to true instead of false"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/reclaim_old_versions: false,/reclaim_old_versions: true,/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::old_version_reclamation_is_count_only_when_disabled -- --exact"
PLACEHOLDER=0
