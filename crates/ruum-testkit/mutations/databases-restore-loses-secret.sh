# A restore leaves a column that was secret at the restore point unconfirmed, so personal: each
# person with view reads it (card MAIL-1, DATABASES-2).
DESCRIPTION="a restore does not give a secret column its class back"
FILE="crates/ruum-core/src/databases/classes/kept.rs"
PERL='s/None => k\.class == DataClass::Secret,/None => false,/'
TESTS="-p ruum-core --lib databases::backups::tests::a_restore_never_makes_a_secret_column_personal -- --exact"
PLACEHOLDER=0
