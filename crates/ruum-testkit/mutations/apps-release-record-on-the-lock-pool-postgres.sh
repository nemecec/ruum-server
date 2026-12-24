# A release holds its record on the pool of the live switches (card PUBLISH-2, second review): with every live
# switch taken no release can hold its record, so each reads it as lost and restores no database. Needs DATABASE_URL.
DESCRIPTION="the records of releases share the connections of the live switches"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/begin_tenant\(self\.run_hold_pool\(\), tenant\)/begin_tenant(self.lock_pool(), tenant)/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::every_release_under_a_live_switch_holds_its_record -- --exact"
PLACEHOLDER=0
