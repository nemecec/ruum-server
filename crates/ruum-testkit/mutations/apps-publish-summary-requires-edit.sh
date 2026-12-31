# getAppDeploymentChanges without the `edit` check (card CHANGESUM): a person who can only view the
# app reads what a preview changes.
DESCRIPTION="getAppDeploymentChanges answers a caller with only view"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/(self\.app_node\(ctx, app_id\)\.await\?;\s+authz::require\([^;]*?)Role::Edit,/${1}Role::View,/'
TESTS="-p ruum-core --lib apps::changes::tests::summary_hash_recheck_memory -- --exact"
PLACEHOLDER=0
