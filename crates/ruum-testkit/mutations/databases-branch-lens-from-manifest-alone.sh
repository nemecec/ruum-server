# Card SQL-SAFE (Kimi review, round 1) mutation: the lens of a new branch takes the classes of the manifest alone.
# Security rule: a branch starts with the stricter class of the store and the manifest, so a drift of the manifest never shows a secret in it. Needs RUUM_DBHOST_URL.
CARD="SQL-SAFE"
DESCRIPTION="the lens of a new branch takes the classes of the manifest alone"
FILE="crates/ruum-core/src/databases/branches.rs"
PERL='s/sync\.classes = super::classes::starting_classes\(&source_rows, &sync\.classes\);/let _ = (&source_rows, &mut sync);/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::a_full_branch_or_copy_never_starts_with_a_weaker_class_of_the_manifest -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
