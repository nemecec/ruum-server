CARD="DB-CLASSES"
DESCRIPTION="The sync removes the secret mark that a person gave a computed column after its reset"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/r\.unconfirmed_reason == Some\(UnconfirmedReason::Redefined\)\n/false\n/'
TESTS="-p ruum-core --lib databases::classes::tests::a_redefined_secret_column_stays_secret -- --exact"
ENV=""
PLACEHOLDER=0
