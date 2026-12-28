# A renamed secret keeps its effective class by identity.
DESCRIPTION="A renamed secret keeps its effective class by identity."
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/old\.column != l\.column && secrets\.contains\(&old\.column\)/old.column == l.column \&\& secrets.contains(\&old.column)/'
TESTS="-p ruum-core --lib databases::classes::tests::memory_store_conforms"
PLACEHOLDER=0
