CARD="DB-CLASSES"
DESCRIPTION="A failed copy that cannot be dropped is in no registry"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/if drop_snapshot\(engine, name\)\.await \{/if drop_snapshot(engine, name).await || true {/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_failed_copy_that_stays_is_dropped_by_the_sweep -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
