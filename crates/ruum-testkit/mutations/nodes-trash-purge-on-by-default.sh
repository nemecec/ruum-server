# The purge of expired trash runs when nobody set RUUM_TRASH_PURGE (card FILES-SAFE, AUTHZ-5). Rule: a
# person decides when data of users is deleted for good.
DESCRIPTION="the purge of expired trash is on by default"
FILE="crates/ruum-core/src/nodes/trash_sweep.rs"
PERL='s/Some\("off"\) => Ok\(Self::Off\)/Some("off") => Ok(Self::On)/'
TESTS="-p ruum-core --lib nodes::trash_sweep::tests::the_purge_is_off_unless_a_person_turns_it_on -- --exact"
PLACEHOLDER=0
