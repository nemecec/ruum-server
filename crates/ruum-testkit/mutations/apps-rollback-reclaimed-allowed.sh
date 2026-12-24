# A rollback in go_live_as does not refuse a version whose artifacts were reclaimed before changing
# state (card IMAGE-LIFE, Rule 2).
DESCRIPTION="go_live_as allows rolling back to a reclaimed version"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/if dep\.artifacts_reclaimed_at\.is_some\(\) \{\n(\s*)return Err\(super::image_gc::version_reclaimed\(dep\.id\)\);\n(\s*)\}\n(\s*)let manifest = dep/if false {\n$1return Err(super::image_gc::version_reclaimed(dep.id));\n$2}\n$3let manifest = dep/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::fifty_publishes_succeed_under_quota_and_kept_versions_roll_back -- --exact"
PLACEHOLDER=0
