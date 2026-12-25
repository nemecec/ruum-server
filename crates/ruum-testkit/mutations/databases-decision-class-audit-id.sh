CARD="DB-CLASSES"
DESCRIPTION="A migration decision loses its approval ID from the class confirmation event"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/"approval_id": approval_id,/"approval_id": approval_id.filter(|_| false),/'
TESTS="-p ruum-core --lib databases::migrations::tests::an_agents_migration_on_live_waits_for_a_person -- --exact"
PLACEHOLDER=0
