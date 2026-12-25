CARD="DB-CLASSES"
DESCRIPTION="A viewer of an app reads the names of tables and routines that a migration closed"
FILE="crates/ruum-core/src/apps/mod.rs"
PERL='s/run\.remove\("closed_to_public"\)/run.remove("closed")/'
TESTS="-p ruum-core --lib apps::tests::deployments_are_read_with_view_and_details_with_edit -- --exact"
PLACEHOLDER=0
