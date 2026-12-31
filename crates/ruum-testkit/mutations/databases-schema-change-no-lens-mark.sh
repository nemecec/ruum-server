# A migration and a schema change through queryDatabase do not set the durable mark of the masking
# views (card DBSAFE).
# Rule: every path that leaves masking views unbuilt leaves a durable mark healed by the sweep.
CARD="DBSAFE"
DESCRIPTION="a schema change does not set databases.lens_pending"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/let new_mark = store\.set_database_lens_pending\(tenant, node, true\)/let new_mark = store.set_database_lens_pending(tenant, node, false)/'
TESTS="-p ruum-core --lib databases::migrations::tests::unbuilt_views_leave_durable_mark_and_heal_across_all_paths -- --exact"
PLACEHOLDER=0
