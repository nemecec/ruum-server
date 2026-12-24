# The old copies of static sites in the blob bucket are deleted without the switch (card IMAGE-LIFE,
# backlog I6-3D-3).
DESCRIPTION="delete_legacy_static defaults to true instead of false"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/delete_legacy_static: false,/delete_legacy_static: true,/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::default_config_disables_all_new_deletions -- --exact"
PLACEHOLDER=0
