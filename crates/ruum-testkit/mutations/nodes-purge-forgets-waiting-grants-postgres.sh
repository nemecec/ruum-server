# A purge does not look at the grants that wait in the outbox (Kimi, TREE1-PURGE-1). Security rule:
# no relationship comes to a purged node.
DESCRIPTION="a waiting grant reaches a purged app"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/\.extend\(waiting\.into_iter\(\)\.map\(RelationshipUpdate::Delete\)\);/.extend(waiting.into_iter().take(0).map(RelationshipUpdate::Delete));/'
TESTS="-p ruum-core --lib nodes::conformance::races::a_waiting_grant_never_reaches_a_purged_app -- --exact"
PLACEHOLDER=0
