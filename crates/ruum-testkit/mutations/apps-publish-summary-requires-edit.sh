# Mutation: getAppDeploymentChanges drops the edit permission check on the app.
DESCRIPTION="getAppDeploymentChanges allows view-only callers without edit"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/authz::require\(&\*self\.deps\.authz, &\*self\.deps\.nodes, ctx, app_id, Role::Edit\)\.await\?;/let _ = (&self.deps.authz, &self.deps.nodes, ctx, app_id, Role::Edit);/'
TESTS=(
  "cargo test -p ruum-core --lib apps::changes::tests::summary_hash_recheck_memory"
  "cargo test -p ruum-testkit --test permissions"
)
