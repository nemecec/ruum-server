# The in-memory bind takes a node that it cannot find for a live one (card PEOPLE; Kimi
# PEOPLE-R3-3). Security rule: no relationship comes to a purged node.
DESCRIPTION="an in-memory email grant on a purged node binds"
FILE="crates/ruum-core/src/sharing/memory.rs"
PERL='s/matches!\(self\.nodes\.is_trashed\(&ctx, node\)\.await, Ok\(false\)\)/!matches!(self.nodes.is_trashed(\&ctx, node).await, Ok(true))/'
TESTS="-p ruum-core --lib apps::roles::tests::a_memory_grant_on_a_purged_node_does_not_bind -- --exact"
PLACEHOLDER=0
