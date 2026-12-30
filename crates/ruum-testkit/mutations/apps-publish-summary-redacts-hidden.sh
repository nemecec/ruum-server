# A node that the caller cannot see counts as seen in the change summary and in an approval
# (card CHANGESUM, backlog S-107).
DESCRIPTION="the change summary shows changes of nodes that the caller may not view"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/let name = match self\.deps\.nodes\.get\(ctx, id\)\.await \{/let name = match self.deps.nodes.get(ctx, id).await { Err(_) => Some(id.to_string()),/'
TESTS="-p ruum-core --lib apps::changes::tests::fewer_rights_redacts_memory -- --exact"
PLACEHOLDER=0
