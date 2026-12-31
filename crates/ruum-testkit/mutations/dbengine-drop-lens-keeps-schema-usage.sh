# drop_lens leaves USAGE on the lens schemas granted while views are unbuilt (card DBSAFE).
# Rule: while masking views are unbuilt, masked reads on any server answer NotReady.
# Needs the data cluster (RUUM_DBHOST_URL).
CARD="DBSAFE"
DESCRIPTION="setup::drop_lens keeps USAGE on lens schemas"
FILE="crates/ruum-dbengine/src/postgres/setup.rs"
PERL='s/let r = \|k\| ident\(role_of\(roles, k\)\);\n    run\(\n        conn,\n        "close the lens schemas while views are unbuilt",[\s\S]*?\.await/Ok(())/'
TESTS="-p ruum-dbengine --lib postgres::tests::lens_rebuild::masked_reads_answer_not_ready_across_engines_while_views_are_unbuilt -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
