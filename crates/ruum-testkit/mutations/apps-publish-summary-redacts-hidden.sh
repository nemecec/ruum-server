# Mutation: getAppDeploymentChanges stops redacting unreadable source folders into hidden.
DESCRIPTION="getAppDeploymentChanges skips source folder view check and leaks unreadable folder IDs"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/let from_node = self\.viewable_node\(ctx, from_id\)\.await\?;/return Ok((raw_source.clone(), None)); let from_node = self.viewable_node(ctx, from_id).await?;/'
TESTS=(
  "cargo test -p ruum-core --lib apps::changes::tests::fewer_rights_redacts_memory"
)
