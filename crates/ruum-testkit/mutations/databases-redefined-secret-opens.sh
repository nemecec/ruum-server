CARD="DB-CLASSES"
DESCRIPTION="A secret computed column becomes personal when its definition changes"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/\*r != UnconfirmedReason::Redefined \|\| !is_secret\(old, manifest\)/*r != UnconfirmedReason::Redefined || !is_secret(old, manifest) || true/'
TESTS="-p ruum-core --lib databases::classes::tests::a_redefined_secret_column_stays_secret -- --exact"
PLACEHOLDER=0
