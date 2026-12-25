CARD="DB-CLASSES"
DESCRIPTION="A column decided as secret is personal until its confirmation"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/&& !secrets\.is_empty\(\)/&& !secrets.is_empty() && false/'
TESTS="-p ruum-core --lib databases::migrations::tests::a_decided_secret_does_not_wait_for_its_confirmation -- --exact"
PLACEHOLDER=0
